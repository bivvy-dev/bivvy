//! Quotes values for commands that a POSIX shell runs or a user copies.

/// Return `value` as one shell word, quoted only when it needs to be.
pub(crate) fn shell_quote(value: &str) -> String {
    let is_safe_bare = !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'_' | b'@' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
                )
        });
    if is_safe_bare {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_values_a_shell_would_split_or_change_are_quoted() {
        for (value, quoted) in [
            ("lint,test", "lint,test"),
            ("unit tests", "'unit tests'"),
            ("it's", "'it'\\''s'"),
            ("", "''"),
        ] {
            assert_eq!(shell_quote(value), quoted);
        }
    }
}
