//! Bounded, incremental structured log parsing and filtering shared by Pod and
//! aggregated streams. Raw lines remain intact for inspection and export.
use beacon_columns::Timestamp;
use beacon_kube::LogBuffer;
use gpui_kit::SharedString;
use regex::{Regex, RegexBuilder};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ops::Range,
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Trace,
    Debug,
    Info,
    Warning,
    Error,
    Unknown,
}
impl Level {
    pub const ALL: [Self; 6] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warning,
        Self::Error,
        Self::Unknown,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Trace => "Trace",
            Self::Debug => "Debug",
            Self::Info => "Info",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Unknown => "Unknown",
        }
    }
    fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "trace" | "10" => Self::Trace,
            "debug" | "20" => Self::Debug,
            "info" | "information" | "notice" | "30" => Self::Info,
            "warn" | "warning" | "40" => Self::Warning,
            "error" | "err" | "fatal" | "critical" | "panic" | "50" | "60" => Self::Error,
            _ => Self::Unknown,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Text,
    Json,
    Logfmt,
}

#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub raw: SharedString,
    pub source: Option<String>,
    pub timestamp: Option<Timestamp>,
    pub format: Format,
    pub fields: BTreeMap<String, String>,
    pub level: Level,
}
impl Record {
    pub fn parse(raw: &str) -> Self {
        let mut payload = raw.trim_start();
        let source = if payload.starts_with('[') {
            payload
                .find("] ")
                .filter(|&end| payload[..end].contains('/') && payload[..end].contains(':'))
                .map(|end| {
                    let source = payload[1..end].to_owned();
                    payload = &payload[end + 2..];
                    source
                })
        } else {
            None
        };
        let timestamp = payload.split_once(' ').and_then(|(time, rest)| {
            time.parse::<Timestamp>().ok().inspect(|_| {
                payload = rest;
            })
        });
        let (format, mut fields) = if payload.starts_with('{')
            && let Ok(Value::Object(object)) = serde_json::from_str::<Value>(payload)
        {
            let mut fields = BTreeMap::new();
            for (name, value) in object {
                flatten(&name, &value, &mut fields, 0);
            }
            (Format::Json, fields)
        } else if let Ok(fields) = logfmt(payload) {
            (Format::Logfmt, fields)
        } else {
            (Format::Text, BTreeMap::new())
        };
        let timestamp = timestamp.or_else(|| {
            ["time", "timestamp", "ts", "@timestamp"]
                .iter()
                .find_map(|key| fields.get(*key)?.parse().ok())
        });
        let level = ["level", "severity", "log.level", "severityText"]
            .iter()
            .find_map(|key| fields.get(*key))
            .map(|value| Level::parse(value))
            .unwrap_or_else(|| {
                payload
                    .split(|ch: char| !ch.is_alphanumeric())
                    .take(5)
                    .map(Level::parse)
                    .find(|level| *level != Level::Unknown)
                    .unwrap_or(Level::Unknown)
            });
        if let Some(source) = &source {
            fields.insert("_source".into(), source.clone());
        }
        Self {
            raw: raw.to_owned().into(),
            source,
            timestamp,
            format,
            fields,
            level,
        }
    }
    fn presentation(&self, filter: &Filter) -> SharedString {
        if !filter.compact || self.format == Format::Text {
            return self.raw.clone();
        }
        let mut parts = Vec::new();
        if let Some(source) = &self.source {
            parts.push(format!("[{source}]"));
        }
        if let Some(timestamp) = self.timestamp {
            parts.push(timestamp.to_string());
        }
        let keys: Vec<_> = if let Some(fields) = &filter.fields {
            fields.iter().cloned().collect()
        } else {
            self.fields
                .keys()
                .filter(|key| {
                    !matches!(
                        key.as_str(),
                        "level"
                            | "severity"
                            | "time"
                            | "timestamp"
                            | "ts"
                            | "@timestamp"
                            | "_source"
                    )
                })
                .cloned()
                .collect()
        };
        for key in keys {
            if let Some(value) = self.fields.get(&key) {
                parts.push(format!("{key}={}", serde_json::to_string(value).unwrap()));
            }
        }
        parts.join(" ").into()
    }
}
fn flatten(prefix: &str, value: &Value, fields: &mut BTreeMap<String, String>, depth: usize) {
    match value {
        Value::Object(values) if !values.is_empty() && depth < 12 => {
            for (key, value) in values {
                flatten(&format!("{prefix}.{key}"), value, fields, depth + 1);
            }
        }
        Value::String(value) => {
            fields.insert(prefix.into(), value.clone());
        }
        value => {
            fields.insert(prefix.into(), value.to_string());
        }
    }
}

/// Strict logfmt: quoted values use JSON escapes, malformed lines remain raw.
/// This also powers field filters, so values with spaces need quotes.
pub(crate) fn logfmt(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut rest = text.trim();
    let mut fields = BTreeMap::new();
    while !rest.is_empty() {
        let key;
        if rest.starts_with('"') {
            let (quoted_key, tail) = quoted(rest)?;
            rest = tail.strip_prefix('=').ok_or_else(|| {
                crate::i18n::text("Use field=value; quote values containing spaces.").to_string()
            })?;
            key = quoted_key;
        } else {
            let end = rest
                .find(|ch: char| ch == '=' || ch.is_whitespace())
                .ok_or_else(|| {
                    crate::i18n::text("Use field=value; quote values containing spaces.")
                        .to_string()
                })?;
            if end == 0 || rest.as_bytes()[end] != b'=' {
                return Err(
                    crate::i18n::text("Use field=value; quote values containing spaces.")
                        .to_string(),
                );
            }
            key = rest[..end].to_owned();
            rest = &rest[end + 1..];
        }
        let value;
        if rest.starts_with('"') {
            let (quoted_value, tail) = quoted(rest)?;
            value = quoted_value;
            rest = tail;
            if rest.chars().next().is_some_and(|ch| !ch.is_whitespace()) {
                return Err(crate::i18n::text("Separate fields with spaces.").to_string());
            }
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            value = rest[..end].to_owned();
            rest = &rest[end..];
        }
        fields.insert(key, value);
        rest = rest.trim_start();
    }
    if fields.is_empty() {
        Err(crate::i18n::text("No structured fields.").to_string())
    } else {
        Ok(fields)
    }
}
fn quoted(rest: &str) -> Result<(String, &str), String> {
    let mut escaped = false;
    for (index, ch) in rest.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            let end = index + 1;
            let value = serde_json::from_str::<String>(&rest[..end])
                .map_err(|_| crate::i18n::text("Invalid quoted field value.").to_string())?;
            return Ok((value, &rest[end..]));
        }
    }
    Err(crate::i18n::text("Unclosed quoted field value.").to_string())
}
pub(crate) fn predicate_text(predicates: &BTreeMap<String, String>) -> String {
    predicates
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                serde_json::to_string(key).unwrap(),
                serde_json::to_string(value).unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Filter {
    pub query: String,
    pub regex: bool,
    pub levels: BTreeSet<String>,
    pub predicates: BTreeMap<String, String>,
    pub fields: Option<BTreeSet<String>>,
    pub compact: bool,
    pub bookmarks: bool,
}
impl Filter {
    fn expression(&self) -> Result<Option<Regex>, String> {
        if !self.regex || self.query.is_empty() {
            return Ok(None);
        }
        RegexBuilder::new(&self.query)
            .case_insensitive(true)
            .size_limit(1024 * 1024)
            .build()
            .map(Some)
            .map_err(|error| {
                crate::i18n::message(
                    "messages.invalid_regular_expression_error",
                    &[("error", (error).to_string())],
                )
                .to_string()
            })
    }
    fn matches_metadata(&self, record: &Record) -> bool {
        (self.levels.is_empty() || self.levels.contains(record.level.label()))
            && self
                .predicates
                .iter()
                .all(|(key, value)| record.fields.get(key).is_some_and(|actual| actual == value))
    }
}

#[derive(Default)]
enum QueryMatcher {
    #[default]
    Empty,
    Ascii(Vec<u8>),
    Unicode(String),
}

impl QueryMatcher {
    fn new(query: &str) -> Self {
        if query.is_empty() {
            Self::Empty
        } else if query.is_ascii() {
            Self::Ascii(query.bytes().map(|b| b.to_ascii_lowercase()).collect())
        } else {
            Self::Unicode(query.to_lowercase())
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Empty => true,
            Self::Ascii(needle) if text.is_ascii() => contains_ascii_ci(text.as_bytes(), needle),
            _ => !self.find_matches(text).is_empty(),
        }
    }

    fn find_matches(&self, text: &str) -> Vec<Range<usize>> {
        match self {
            Self::Empty => Vec::new(),
            Self::Ascii(needle) if text.is_ascii() => find_ascii_ci(text.as_bytes(), needle),
            Self::Ascii(needle) => {
                // Non-ASCII text can expand characters during Unicode case folding
                // (e.g. Turkish `İ` -> `i\u{307}`), so map back through UTF-8 boundaries.
                let query = std::str::from_utf8(needle).unwrap_or_default();
                find_unicode_ci(text, query)
            }
            Self::Unicode(query) => find_unicode_ci(text, query),
        }
    }
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let len = needle.len();
    if len == 0 {
        return true;
    }
    if haystack.len() < len {
        return false;
    }
    let first = needle[0];
    let limit = haystack.len() - len;
    for i in 0..=limit {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i + 1..i + len]
                .iter()
                .zip(&needle[1..])
                .all(|(h, n)| h.to_ascii_lowercase() == *n)
        {
            return true;
        }
    }
    false
}

fn find_ascii_ci(haystack: &[u8], needle: &[u8]) -> Vec<Range<usize>> {
    let len = needle.len();
    if len == 0 || haystack.len() < len {
        return Vec::new();
    }
    let first = needle[0];
    let mut ranges = Vec::new();
    let mut i = 0;
    let limit = haystack.len() - len;
    while i <= limit {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i + 1..i + len]
                .iter()
                .zip(&needle[1..])
                .all(|(h, n)| h.to_ascii_lowercase() == *n)
        {
            ranges.push(i..i + len);
            i += len;
        } else {
            i += 1;
        }
    }
    ranges
}

fn find_unicode_ci(text: &str, lowered_query: &str) -> Vec<Range<usize>> {
    if lowered_query.is_empty() {
        return Vec::new();
    }
    let mut lower = String::with_capacity(text.len());
    let mut original = Vec::with_capacity(text.len());
    for (start, ch) in text.char_indices() {
        let range = start..start + ch.len_utf8();
        for lowered in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            let encoded = lowered.encode_utf8(&mut buf);
            original.extend(std::iter::repeat_n(range.clone(), encoded.len()));
            lower.push_str(encoded);
        }
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (start, matched) in lower.match_indices(lowered_query) {
        let range = original[start].start..original[start + matched.len() - 1].end;
        if let Some(last) = ranges.last_mut()
            && last.end > range.start
        {
            last.end = last.end.max(range.end);
        } else {
            ranges.push(range);
        }
    }
    ranges
}

#[derive(Clone)]
pub(crate) struct Row {
    pub id: usize,
    pub text: SharedString,
    pub record: Arc<Record>,
    pub matches: Vec<Range<usize>>,
    pub bookmarked: bool,
}
#[derive(Default)]
pub(crate) struct Display {
    pub rows: VecDeque<Row>,
    records: VecDeque<(i64, usize, Arc<Record>)>, // sequence, session ID, parsed line
    pub bookmarks: BTreeMap<usize, Arc<Record>>,
    pub fields: BTreeMap<String, usize>,
    pub error: Option<String>,
    filter: Filter,
    expression: Option<Regex>,
    query_matcher: QueryMatcher,
    revision: u64,
    seen: i64,
    next_id: usize,
    dirty: bool,
    source: Option<String>,
}
pub(crate) struct Change {
    pub reset: bool,
    pub removed: usize,
    pub added: usize,
    pub prepended: usize,
}
impl Display {
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn set_source(&mut self, source: String) {
        self.source = Some(source);
    }
    pub fn reset_stream(&mut self) {
        self.records.clear();
        self.fields.clear();
        self.rows.clear();
        self.seen = 0;
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn toggle_bookmark(&mut self, id: usize) {
        if self.bookmarks.remove(&id).is_none()
            && let Some((_, _, record)) = self.records.iter().find(|(_, row, _)| *row == id)
        {
            self.bookmarks.insert(id, record.clone());
        }
        self.dirty = true;
    }
    pub fn record(&self, id: usize) -> Option<Arc<Record>> {
        self.records
            .iter()
            .find(|(_, row, _)| *row == id)
            .map(|(_, _, record)| record.clone())
            .or_else(|| self.bookmarks.get(&id).cloned())
    }
    #[cfg(test)]
    pub fn update(&mut self, logs: &LogBuffer, query: &str) -> Change {
        self.update_with(
            logs,
            &Filter {
                query: query.into(),
                ..Default::default()
            },
        )
    }
    pub fn update_with(&mut self, logs: &LogBuffer, filter: &Filter) -> Change {
        let first = logs.first_sequence();
        let total = first + logs.len() as i64;
        if total < self.seen {
            self.reset_stream();
        }
        let changed = filter != &self.filter;
        let reset = self.dirty || changed;
        if changed {
            self.query_matcher = if filter.regex {
                QueryMatcher::Empty
            } else {
                QueryMatcher::new(&filter.query)
            };
            match filter.expression() {
                Ok(expression) => {
                    self.expression = expression;
                    self.error = None;
                }
                Err(error) => {
                    self.expression = None;
                    self.error = Some(error);
                }
            }
        }
        self.dirty = false;
        self.filter = filter.clone();
        let old = self.rows.len();
        if reset {
            self.rows.clear();
        }
        while self.records.front().is_some_and(|(seq, _, _)| *seq < first) {
            let (_, id, record) = self.records.pop_front().unwrap();
            if !filter.bookmarks && self.rows.front().is_some_and(|row| row.id == id) {
                self.rows.pop_front();
            }
            for key in record.fields.keys() {
                if let Some(count) = self.fields.get_mut(key) {
                    *count -= 1;
                    if *count == 0 {
                        self.fields.remove(key);
                    }
                }
            }
        }
        let removed = old - self.rows.len();
        let project_new = !reset && !filter.bookmarks;
        let retained = self.rows.len();
        let prefix_end = self
            .records
            .front()
            .map_or(self.seen, |r| r.0)
            .clamp(first, total);
        let prefix = (prefix_end - first) as usize;
        for (index, text) in logs.lines().take(prefix).enumerate().rev() {
            let (id, record) = self.parse_line(text);
            if project_new && let Some(row) = self.row(id, &record) {
                self.rows.push_front(row);
            }
            self.records.push_front((first + index as i64, id, record));
        }
        let prepended = self.rows.len() - retained;
        let before_append = self.rows.len();
        for (index, text) in logs
            .lines()
            .enumerate()
            .skip((self.seen.max(first) - first) as usize)
        {
            let (id, record) = self.parse_line(text);
            if project_new && let Some(row) = self.row(id, &record) {
                self.rows.push_back(row);
            }
            self.records.push_back((first + index as i64, id, record));
        }
        self.seen = total;
        if reset && filter.bookmarks {
            self.rows = self
                .bookmarks
                .iter()
                .filter_map(|(&id, record)| self.row(id, record))
                .collect();
        } else if reset {
            self.rows = self
                .records
                .iter()
                .filter_map(|(_, id, record)| self.row(*id, record))
                .collect();
        }
        let added = self.rows.len().saturating_sub(before_append);
        if reset || removed > 0 || added > 0 || prepended > 0 {
            self.revision = self.revision.wrapping_add(1);
        }
        Change {
            reset,
            removed,
            added,
            prepended,
        }
    }

    fn parse_line(&mut self, text: &str) -> (usize, Arc<Record>) {
        let mut record = Record::parse(text);
        if record.source.is_none()
            && let Some(source) = &self.source
        {
            record.source = Some(source.clone());
            record.fields.insert("_source".into(), source.clone());
        }
        for key in record.fields.keys() {
            *self.fields.entry(key.clone()).or_default() += 1;
        }
        let id = self.next_id;
        self.next_id += 1;
        (id, Arc::new(record))
    }

    fn row(&self, id: usize, record: &Arc<Record>) -> Option<Row> {
        if self.error.is_some() || !self.filter.matches_metadata(record) {
            return None;
        }
        let raw_is_display = !self.filter.compact || record.format == Format::Text;
        let regex = self.expression.as_ref();
        let (text, matches) = if let Some(regex) = regex {
            if raw_is_display {
                let mut found = regex
                    .find_iter(&record.raw)
                    .filter(|found| !found.is_empty())
                    .map(|found| found.range())
                    .peekable();
                if found.peek().is_none() && !regex.is_match(&record.raw) {
                    return None;
                }
                (record.raw.clone(), found.collect())
            } else {
                if !regex.is_match(&record.raw) {
                    return None;
                }
                let text = record.presentation(&self.filter);
                let matches = regex
                    .find_iter(&text)
                    .filter(|found| !found.is_empty())
                    .map(|found| found.range())
                    .collect();
                (text, matches)
            }
        } else if !self.query_matcher.is_empty() {
            if raw_is_display {
                let matches = self.query_matcher.find_matches(&record.raw);
                if matches.is_empty() {
                    return None;
                }
                (record.raw.clone(), matches)
            } else {
                if !self.query_matcher.is_match(&record.raw) {
                    return None;
                }
                let text = record.presentation(&self.filter);
                let matches = self.query_matcher.find_matches(&text);
                (text, matches)
            }
        } else {
            (record.presentation(&self.filter), Vec::new())
        };
        Some(Row {
            id,
            text,
            record: record.clone(),
            matches,
            bookmarked: self.bookmarks.contains_key(&id),
        })
    }

    /// Export always keeps the original lines, independent of field projection.
    pub fn text(&self) -> String {
        self.rows
            .iter()
            .map(|row| row.record.raw.as_ref())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Literal, case-insensitive Unicode search; map expanded lowercase characters
/// back to the original UTF-8 boundaries before highlighting.
#[cfg(test)]
pub(crate) fn matches(text: &str, query: &str) -> Vec<Range<usize>> {
    QueryMatcher::new(query).find_matches(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_matches_keep_original_boundaries_and_literal_punctuation() {
        assert_eq!(matches("İ ERROR 错误 error", "error"), vec![3..8, 16..21]);
        assert_eq!(matches("İ", "i"), vec![0..2]);
        assert_eq!(matches("a.*b A.*B", ".*"), vec![1..3, 6..8]);
        assert_eq!(matches("错误错误", "错误"), vec![0..6, 6..12]);
        assert_eq!(matches("aaaa", "aa"), vec![0..2, 2..4]);
        assert_eq!(
            matches("Error error ERROR", "error"),
            vec![0..5, 6..11, 12..17]
        );
        assert!(matches("abc", "").is_empty());
    }
    #[test]
    fn json_logfmt_prefixes_nested_fields_and_malformed_lines() {
        let line = "[default/web:app] 2026-10-13T12:00:00.123Z {\"level\":\"fatal\",\"msg\":\"错误\",\"http\":{\"status\":503},\"tags\":[\"api\"]}";
        let record = Record::parse(line);
        assert_eq!(record.format, Format::Json);
        assert_eq!(record.level, Level::Error);
        assert_eq!(record.fields["http.status"], "503");
        assert_eq!(record.fields["tags"], "[\"api\"]");
        assert_eq!(record.raw.as_ref(), line);
        assert_eq!(record.source.as_deref(), Some("default/web:app"));
        assert!(record.timestamp.is_some());
        let record = Record::parse("level=warn msg=\"a quoted \\\"value\\\"\" empty= count=2");
        assert_eq!(record.format, Format::Logfmt);
        assert_eq!(record.fields["msg"], "a quoted \"value\"");
        assert_eq!(record.fields["empty"], "");
        assert_eq!(record.level, Level::Warning);
        assert_eq!(
            Record::parse("level=warn msg=\"unclosed").format,
            Format::Text
        );
    }
    #[test]
    fn field_filters_round_trip_quoted_keys_values_and_unicode() {
        let predicates = BTreeMap::from([
            ("http status".into(), "503".into()),
            ("a=b".into(), "quoted \"value\" 中文".into()),
        ]);
        assert_eq!(logfmt(&predicate_text(&predicates)).unwrap(), predicates);
    }
    #[test]
    fn filters_projection_bookmarks_and_raw_export_are_independent() {
        let mut logs = LogBuffer::new();
        logs.extend(
            [
                "{\"level\":\"error\",\"msg\":\"request failed\",\"status\":503}",
                "level=info msg=ready",
            ]
            .map(str::to_string),
        );
        let mut display = Display::default();
        let filter = Filter {
            query: "request.*failed".into(),
            regex: true,
            compact: true,
            fields: Some(BTreeSet::from(["msg".into()])),
            predicates: BTreeMap::from([("status".into(), "503".into())]),
            levels: BTreeSet::from(["Error".into()]),
            ..Default::default()
        };
        display.update_with(&logs, &filter);
        assert_eq!(display.rows.len(), 1);
        assert!(!display.rows[0].text.contains("status"));
        assert!(display.text().contains("\"status\":503"));
        assert!(!display.rows[0].matches.is_empty());
        display.toggle_bookmark(0);
        display.update_with(&logs, &filter);
        assert!(display.rows[0].bookmarked);
        display.reset_stream();
        logs.clear();
        logs.push("new line".into());
        display.update_with(
            &logs,
            &Filter {
                bookmarks: true,
                ..Default::default()
            },
        );
        assert_eq!(display.rows.len(), 1);
        assert!(display.rows[0].record.raw.contains("failed"));
        display.update_with(
            &logs,
            &Filter {
                query: "[".into(),
                regex: true,
                ..Default::default()
            },
        );
        assert!(display.rows.is_empty());
        assert!(
            display
                .error
                .as_ref()
                .unwrap()
                .contains("regular expression")
        );
    }
    #[test]
    fn backfill_preserves_visible_row_ids_filters_bookmarks_and_eviction_order() {
        let mut logs = LogBuffer::new();
        let mut display = Display::default();
        logs.extend(["info live".into(), "error live".into()]);
        display.update(&logs, "error");
        let id = display.rows[0].id;
        display.toggle_bookmark(id);
        display.update(&logs, "error");
        logs.prepend(vec!["info older".into(), "error older".into()], 0);
        logs.push("error newer".into());
        let change = display.update(&logs, "error");
        assert!(!change.reset);
        assert_eq!((change.removed, change.prepended, change.added), (0, 1, 1));
        assert_eq!(display.text(), "error older\nerror live\nerror newer");
        assert_eq!(display.rows[1].id, id);
        assert!(display.rows[1].bookmarked);
        for _ in 0..50_000 {
            logs.push("ok".into());
        }
        display.update(&logs, "error");
        assert!(display.rows.is_empty());
        assert_eq!(display.record(id).unwrap().raw.as_ref(), "error live");
    }

    #[test]
    fn search_updates_follow_appends_query_changes_and_ring_eviction() {
        let mut logs = LogBuffer::new();
        let mut display = Display::default();
        logs.extend(["INFO boot".into(), "ERROR first".into()]);
        display.update(&logs, "error");
        assert_eq!(display.text(), "ERROR first");
        logs.extend(["info ready".into(), "error second".into()]);
        let change = display.update(&logs, "error");
        assert!(!change.reset);
        assert_eq!(change.added, 1);
        assert_eq!(display.text(), "ERROR first\nerror second");
        display.update(&logs, "ready");
        assert_eq!(display.text(), "info ready");
        for _ in 0..50_000 {
            logs.push("INFO new".into());
        }
        display.update(&logs, "ready");
        assert!(display.rows.is_empty());
        logs.clear();
        logs.push("ready again".into());
        assert!(display.update(&logs, "ready").reset);
        assert_eq!(display.text(), "ready again");
    }

    #[test]
    #[ignore = "performance benchmark; run with --ignored --nocapture"]
    fn bench_50k_structured_logs_ingest_and_search() {
        use std::hint::black_box;
        use std::time::Instant;

        let make_line = |i: usize| -> String {
            let level = match i % 20 {
                0 => "error",
                1..=3 => "warn",
                _ => "info",
            };
            let status = if i.is_multiple_of(20) { 503 } else { 200 };
            let service = match i % 4 {
                0 => "checkout",
                1 => "payments",
                2 => "inventory",
                _ => "gateway",
            };
            let msg = if i.is_multiple_of(40) {
                "upstream timeout waiting for response"
            } else if i % 40 == 20 {
                "connection reset by peer"
            } else {
                "request completed successfully"
            };
            match i % 10 {
                0..=4 => format!(
                    "2026-04-08T12:00:{:02}.{:03}Z {{\"level\":\"{level}\",\"service\":\"{service}\",\"http\":{{\"status\":{status},\"latency_ms\":{}}},\"req_id\":\"req-{i:06}\",\"msg\":\"{msg}\"}}",
                    (i / 1000) % 60,
                    i % 1000,
                    (i % 250) + 5
                ),
                5..=7 => format!(
                    "2026-04-08T12:00:{:02}.{:03}Z level={level} service={service} status={status} req_id=req-{i:06} msg=\"{msg}\"",
                    (i / 1000) % 60,
                    i % 1000
                ),
                _ => format!(
                    "2026-04-08T12:00:{:02}.{:03}Z [{level}] {service}: {msg} (status={status} req-{i:06})",
                    (i / 1000) % 60,
                    i % 1000
                ),
            }
        };

        let initial_lines: Vec<String> = (0..50_000).map(make_line).collect();
        let append_lines: Vec<String> = (50_000..52_000).map(make_line).collect();

        let mut logs = LogBuffer::new();
        let t0 = Instant::now();
        logs.extend(initial_lines);
        let buffer_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(logs.len(), 50_000);

        let mut display = Display::default();
        let empty = Filter::default();
        let t1 = Instant::now();
        let init_change = display.update_with(&logs, &empty);
        let initial_parse_ms = t1.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(display.rows.len(), 50_000);
        assert_eq!(init_change.added, 50_000);

        let t2 = Instant::now();
        logs.extend(append_lines);
        let inc_change = display.update_with(&logs, &empty);
        let incremental_2k_ms = t2.elapsed().as_secs_f64() * 1_000.0;
        assert!(!inc_change.reset);
        assert_eq!(inc_change.removed, 2_000);
        assert_eq!(inc_change.added, 2_000);

        let level_query_filter = Filter {
            query: "timeout".into(),
            levels: BTreeSet::from(["Error".into()]),
            ..Default::default()
        };
        let t3 = Instant::now();
        display.update_with(&logs, &level_query_filter);
        let level_query_ms = t3.elapsed().as_secs_f64() * 1_000.0;
        let level_query_hits = display.rows.len();
        assert!(level_query_hits > 0);

        let predicate_filter = Filter {
            predicates: BTreeMap::from([
                ("service".into(), "checkout".into()),
                ("http.status".into(), "503".into()),
            ]),
            ..Default::default()
        };
        let t4 = Instant::now();
        display.update_with(&logs, &predicate_filter);
        let predicate_ms = t4.elapsed().as_secs_f64() * 1_000.0;
        let predicate_hits = display.rows.len();
        assert!(predicate_hits > 0);

        let regex_filter = Filter {
            query: "timeout|connection reset|status=50[0-9]".into(),
            regex: true,
            ..Default::default()
        };
        let t5 = Instant::now();
        display.update_with(&logs, &regex_filter);
        let regex_ms = t5.elapsed().as_secs_f64() * 1_000.0;
        let regex_hits = display.rows.len();
        assert!(regex_hits > 0);

        let compact_filter = Filter {
            compact: true,
            ..Default::default()
        };
        let t6 = Instant::now();
        display.update_with(&logs, &compact_filter);
        let compact_ms = t6.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(display.rows.len(), 50_000);

        black_box((level_query_hits, predicate_hits, regex_hits));
        println!(
            "[beacon-ui::pod_logs] lines=50000 buffer_extend={buffer_ms:.2}ms \
             initial_parse={initial_parse_ms:.2}ms incremental_2k_with_evict={incremental_2k_ms:.2}ms \
             level_plus_ascii_query={level_query_ms:.2}ms (hits={level_query_hits}) \
             predicate_filter={predicate_ms:.2}ms (hits={predicate_hits}) \
             regex_search={regex_ms:.2}ms (hits={regex_hits}) \
             compact_50k={compact_ms:.2}ms",
        );
    }
}
