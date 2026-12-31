//! ConfigMap values are opaque strings. Only explicit editor actions change bytes.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Format {
    lf: bool,
    crlf: bool,
    cr: bool,
    pub final_newline: bool,
    pub trailing_space: bool,
}

impl Format {
    pub fn detect(text: &str) -> Self {
        let mut format = Self::default();
        for (body, ending) in lines(text) {
            match ending {
                "\r\n" => format.crlf = true,
                "\n" => format.lf = true,
                "\r" => format.cr = true,
                _ => {}
            }
            format.final_newline = !ending.is_empty();
            format.trailing_space |= body.ends_with([' ', '\t']);
        }
        format
    }

    pub fn label(self) -> &'static str {
        match (self.lf, self.crlf, self.cr) {
            (true, false, false) => "LF",
            (false, true, false) => "CRLF",
            (false, false, true) => "CR",
            (false, false, false) => "Single line",
            _ => "Mixed",
        }
    }

    pub fn has_cr(self) -> bool {
        self.crlf || self.cr
    }

    pub fn multiline(self) -> bool {
        self.lf || self.has_cr()
    }
}

pub(crate) enum Cleanup {
    ConvertToLf,
    TrimTrailingSpace,
}

impl Cleanup {
    pub fn apply(self, text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        for (body, ending) in lines(text) {
            match self {
                Self::ConvertToLf => {
                    result.push_str(body);
                    if !ending.is_empty() {
                        result.push('\n');
                    }
                }
                Self::TrimTrailingSpace => {
                    result.push_str(body.trim_end_matches([' ', '\t']));
                    result.push_str(ending);
                }
            }
        }
        result
    }
}

// str::lines discards the terminators and cannot distinguish a missing final
// newline. Keep each terminator intact, including a lone carriage return.
fn lines(mut text: &str) -> impl Iterator<Item = (&str, &str)> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let (body, rest) = text.split_at(text.find(['\r', '\n']).unwrap_or(text.len()));
        let (ending, tail) = rest.split_at(if rest.starts_with("\r\n") {
            2
        } else {
            rest.len().min(1)
        });
        text = tail;
        Some((body, ending))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_windows_unix_mixed_and_literal_escapes() {
        for (input, label) in [
            ("", "Single line"),
            (r"a\nb\r\n", "Single line"),
            ("a\nb\n", "LF"),
            ("a\r\nb\r\n", "CRLF"),
            ("a\rb", "CR"),
            ("a\r\nb\n", "Mixed"),
            ("a\r\rb\n", "Mixed"),
        ] {
            assert_eq!(Format::detect(input).label(), label);
        }
    }

    #[test]
    fn cleanup_preserves_indent_blank_lines_literal_escapes_and_final_newlines() {
        let raw = "\t配置: \\n \t\r\n  \r\nx\ty\r  end \t";
        let trimmed = Cleanup::TrimTrailingSpace.apply(raw);
        assert_eq!(trimmed, "\t配置: \\n\r\n\r\nx\ty\r  end");
        assert!(!Format::detect(&trimmed).trailing_space);
        assert_eq!(
            Cleanup::ConvertToLf.apply(raw),
            "\t配置: \\n \t\n  \nx\ty\n  end \t"
        );
        for suffix in ["", "\r\n", "\r\n\r\n"] {
            let text = Cleanup::ConvertToLf.apply(&format!("{trimmed}{suffix}"));
            let data = serde_json::json!({"config":text});
            let yaml = serde_saphyr::to_string(&data).unwrap();
            assert!(yaml.contains("config: |"), "{yaml}");
            assert_eq!(
                serde_saphyr::from_str::<serde_json::Value>(&yaml).unwrap(),
                data
            );
            assert_eq!(Format::detect(&text).final_newline, !suffix.is_empty());
        }
    }
}
