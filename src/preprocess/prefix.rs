// Character-level preprocessing: ident detection, line splicing, comment stripping,
// and C string escaping. These operate on raw source text before tokenization.

pub fn is_ident_start(ch: char) -> bool {
    // GCC and Clang accept `$` in identifiers (Darwin's `close$NOCANCEL`).
    ch == '_' || ch == '$' || unicode_ident::is_xid_start(ch)
}

pub fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch == '$' || unicode_ident::is_xid_continue(ch)
}

/// Splits physical lines joined by backslash-newline (or backslash-CR, backslash-CR-LF).
pub fn splice_continued_lines(source: &str) -> String {
    splice_with_line_counts(source).0
}

/// Count physical source lines consumed by each logical line. Directives
/// can span lines without moving subsequent __LINE__ and #line locations.
pub fn splice_with_line_counts(source: &str) -> (String, Vec<usize>) {
    let mut counts = Vec::new();
    let mut lines = 1;
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some('\n') => {
                    chars.next();
                    lines += 1;
                    continue;
                }
                Some('\r') => {
                    chars.next();
                    lines += 1;
                    if matches!(chars.peek(), Some('\n')) {
                        chars.next();
                    }
                    continue;
                }
                _ => {}
            }
        }
        if ch == '\n' || (ch == '\r' && chars.peek() != Some(&'\n')) {
            counts.push(lines);
            lines = 1;
        }
        out.push(ch);
    }
    counts.push(lines);
    (out, counts)
}

/// Strips C comments (// and /* */) from source text, respecting string/char literals.
pub fn strip_comments(source: &str) -> Result<String, String> {
    strip_comments_with_hash(source, false)
}

/// x86 and RISC-V accept a hash comment after an instruction. Ignore quotes
/// within the comment, while leaving CPP # and ## on directive lines intact.
pub fn strip_comments_with_hash(source: &str, hash: bool) -> Result<String, String> {
    fn line_prefix(s: &str) -> &str {
        s.rsplit(['\n', '\r'])
            .next()
            .unwrap_or_default()
            .trim_start()
    }
    let mut following_lines = String::new();
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' if out
                .chars()
                .next_back()
                .is_some_and(|previous| previous.is_ascii_hexdigit())
                && chars.peek().is_some_and(|next| next.is_ascii_hexdigit()) =>
            {
                out.push(ch);
            }
            '"' | '\'' => {
                out.push(ch);
                let quote = ch;
                let mut escaped = false;
                for inner in chars.by_ref() {
                    out.push(inner);
                    if matches!(inner, '\n' | '\r') {
                        break;
                    }
                    if escaped {
                        escaped = false;
                    } else if inner == '\\' {
                        escaped = true;
                    } else if inner == quote {
                        break;
                    }
                }
            }
            '#' if hash && {
                let prefix = line_prefix(&out);
                !prefix.is_empty() && !prefix.starts_with('#') && !prefix.starts_with("%:")
            } =>
            {
                while chars.next_if(|c| !matches!(c, '\n' | '\r')).is_some() {}
            }
            '/' if matches!(chars.peek(), Some('/')) => {
                while chars.next_if(|c| !matches!(c, '\n' | '\r')).is_some() {}
            }
            '/' if matches!(chars.peek(), Some('*')) => {
                chars.next();
                let mut closed = false;
                // A block comment is a single space even across lines.
                // Defer its newlines until the end of the directive so it
                // stays a single directive and subsequent __LINE__ is exact.
                let prefix = line_prefix(&out);
                let directive = prefix.starts_with('#') || prefix.starts_with("%:");
                let mut previous = '\0';
                for inner in chars.by_ref() {
                    if matches!(inner, '\n' | '\r') {
                        if directive {
                            following_lines.push(inner);
                        } else {
                            out.push(inner);
                        }
                    } else if previous == '*' && inner == '/' {
                        closed = true;
                        break;
                    }
                    previous = inner;
                }
                if !closed {
                    return Err("unterminated block comment in preprocessor input".to_string());
                }
                out.push(' ');
            }
            '\n' | '\r' if !following_lines.is_empty() => {
                out.push_str(&following_lines);
                following_lines.clear();
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    Ok(out)
}

/// Escape a string for use as a C string literal (for __FILE__ etc.).
pub fn escape_c_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' | '\t' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_comments_preserves_c23_digit_separators() -> Result<(), String> {
        assert_eq!(
            strip_comments("int value = 0xca'fe /* ignored */;\n")?,
            "int value = 0xca'fe  ;\n"
        );
        Ok(())
    }

    #[test]
    fn strip_comments_handles_bare_carriage_return_lines() -> Result<(), String> {
        assert_eq!(
            strip_comments("int first; // comment\rint second;\r")?,
            "int first; \rint second;\r"
        );
        assert_eq!(
            strip_comments("int first; /* comment\rstill comment */ int second;")?,
            "int first; \r  int second;"
        );
        Ok(())
    }
}
