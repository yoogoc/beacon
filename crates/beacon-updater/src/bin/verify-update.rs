//! Release gate: the key built into clients must verify every published file
//! and the signed `update.json` manifest must match the packaged assets.
use anyhow::{Context, Result, bail};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const MAX_PACKAGE: u64 = 2 * 1024 * 1024 * 1024;

fn verify_directory(
    path: &Path,
    key: &str,
    verified: &mut HashMap<String, PathBuf>,
) -> Result<usize> {
    let mut count = 0;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?.path();
        if entry.is_dir() {
            count += verify_directory(&entry, key, verified)?;
        } else if entry.extension().is_some_and(|s| s == "sig") {
            let package = entry.with_extension("");
            beacon_updater::verify_package(key, &package, std::fs::read_to_string(&entry)?.trim())
                .with_context(|| format!("Could not verify {}", package.display()))?;
            if let Some(name) = package.file_name().and_then(|n| n.to_str()) {
                verified.insert(name.to_owned(), package);
            }
            count += 1;
        }
    }
    Ok(count)
}

fn percent_decode(segment: &str) -> Result<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                bail!("Invalid percent-encoding in asset URL filename: {segment}");
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])?;
            decoded.push(u8::from_str_radix(hex, 16)?);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    Ok(String::from_utf8(decoded)?)
}

fn verify_manifest(
    directory: &Path,
    key: &str,
    repository: &str,
    verified: &HashMap<String, PathBuf>,
) -> Result<usize> {
    let manifest_path = directory.join("update.json");
    if !manifest_path.exists() {
        return Ok(0);
    }
    let sig_path = directory.join("update.json.sig");
    anyhow::ensure!(
        sig_path.is_file(),
        "update.json is present without a matching update.json.sig"
    );
    let bytes = std::fs::read(&manifest_path)
        .with_context(|| format!("Could not read {}", manifest_path.display()))?;
    let manifest: beacon_updater::Manifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid JSON in {}", manifest_path.display()))?;
    anyhow::ensure!(
        !manifest.platforms.is_empty(),
        "update.json must list at least one platform asset"
    );
    let tag = format!("v{}", manifest.version);
    for (platform, asset) in &manifest.platforms {
        beacon_updater::validate_asset_url_for_repository(&asset.url, repository, &tag)
            .with_context(|| format!("Invalid URL for platform {platform}: {}", asset.url))?;
        anyhow::ensure!(
            asset.size > 0 && asset.size <= MAX_PACKAGE,
            "Invalid asset size for platform {platform}: {}",
            asset.size
        );
        let raw_name = asset
            .url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .context("Asset URL has no filename segment")?;
        let filename = percent_decode(raw_name)?;
        let package = verified.get(&filename).with_context(|| {
            format!(
                "Manifest platform {platform} references unverified or missing asset {filename}"
            )
        })?;
        let actual_size = std::fs::metadata(package)?.len();
        anyhow::ensure!(
            actual_size == asset.size,
            "Manifest size mismatch for {platform} ({filename}): manifest says {}, file is {actual_size}",
            asset.size
        );
        beacon_updater::verify_package(key, package, asset.signature.trim()).with_context(
            || {
                format!(
                    "Embedded manifest signature failed for {platform} ({})",
                    package.display()
                )
            },
        )?;
    }
    Ok(manifest.platforms.len())
}

fn main() -> Result<()> {
    let directory = std::env::args_os()
        .nth(1)
        .context("Usage: verify-update ARTIFACTS_DIRECTORY")?;
    let key = std::env::var("BEACON_UPDATE_PUBLIC_KEY")
        .context("BEACON_UPDATE_PUBLIC_KEY is required")?;
    let repository = std::env::var("GITHUB_REPOSITORY")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| beacon_updater::REPOSITORY.to_owned());
    let directory = Path::new(&directory);
    let mut verified = HashMap::new();
    let count = verify_directory(directory, &key, &mut verified)?;
    anyhow::ensure!(count > 0, "No signed packages were found");
    let manifest_platforms = verify_manifest(directory, &key, &repository, &verified)?;
    println!(
        "Verified {count} signed update assets ({manifest_platforms} manifest platform entries)."
    );
    Ok(())
}
