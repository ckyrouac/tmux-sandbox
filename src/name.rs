use anyhow::bail;
use regex::Regex;

/// Validate a sandbox name: must start with letter/digit, contain only letters, digits, or hyphens.
pub fn validate_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() {
        bail!("sandbox name must be non-empty");
    }
    let re = Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9-]*$").unwrap();
    if !re.is_match(name) {
        bail!("sandbox name must start with a letter/digit and contain only letters, digits, or hyphens");
    }
    Ok(())
}

pub fn tmux_session(name: &str) -> String {
    format!("sandbox/{}", name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_names() {
        assert!(validate_name("test").is_ok());
        assert!(validate_name("test-sandbox").is_ok());
        assert!(validate_name("12345").is_ok());
        assert!(validate_name("a1b2c3").is_ok());
    }

    #[test]
    fn test_invalid_names() {
        assert!(validate_name("").is_err());
        assert!(validate_name("-badname").is_err());
        assert!(validate_name("bad name").is_err());
        assert!(validate_name("bad/name").is_err());
        assert!(validate_name("bad@name!").is_err());
        assert!(validate_name("my_underscored_name").is_err());
        assert!(validate_name("v1.2.3").is_err());
    }

    #[test]
    fn test_tmux_session() {
        assert_eq!(tmux_session("test"), "sandbox/test");
    }
}
