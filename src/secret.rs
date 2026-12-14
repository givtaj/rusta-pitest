//! Secret values read from environment variables or from files.
//!
//! Every environment binding also accepts the Docker secrets convention: when
//! `NAME` is not set, `NAME_FILE` may name a file that holds the value, such as
//! `/run/secrets/api_token`. Container settings then show only the file's path.
//! Neither the value nor the path appears in an error, since a path argument
//! may be a misplaced secret.
use std::{ffi::OsString, fs::File, io::Read, path::Path};

/// Largest secret file read, in bytes.
pub const MAX_FILE_BYTES: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum SecretError {
    /// Neither `NAME` nor `NAME_FILE` is set, or `NAME` is not UTF-8.
    Missing,
    /// Both `NAME` and `NAME_FILE` are set.
    Ambiguous,
    /// The file cannot be opened or read.
    Unreadable,
    /// The file is larger than [`MAX_FILE_BYTES`].
    TooLarge,
    /// The file is not UTF-8 text.
    NotText,
}

impl SecretError {
    /// A workload error code. `missing` is the caller's own code for an unset
    /// variable; the other codes name no variable, as workload errors never do.
    pub fn code(&self, missing: &str) -> String {
        match self {
            Self::Missing => missing.into(),
            Self::Ambiguous => "environment_and_file_both_set".into(),
            Self::Unreadable => "environment_file_unreadable".into(),
            Self::TooLarge => "environment_file_exceeds_65536_bytes".into(),
            Self::NotText => "environment_file_not_utf8".into(),
        }
    }

    /// What went wrong with a file, for messages that already name its option.
    pub fn file_problem(&self) -> &'static str {
        match self {
            Self::TooLarge => "is over 65536 bytes",
            Self::NotText => "is not UTF-8 text",
            Self::Missing | Self::Ambiguous | Self::Unreadable => "cannot be read",
        }
    }
}

/// Read a value from a file. Trailing line breaks, which editors and `echo`
/// add, are removed; everything else is kept as written.
pub fn read_file(path: &Path) -> Result<String, SecretError> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| SecretError::Unreadable)?
        .take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| SecretError::Unreadable)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(SecretError::TooLarge);
    }
    let mut text = String::from_utf8(bytes).map_err(|_| SecretError::NotText)?;
    let kept = text.trim_end_matches(['\r', '\n']).len();
    text.truncate(kept);
    Ok(text)
}

/// The value bound to `variable`: the variable itself, or the contents of the
/// file named by `variable` + `_FILE`.
pub fn env_or_file(variable: &str) -> Result<String, SecretError> {
    env_or_file_with(variable, |name| std::env::var_os(name))
}

pub fn env_or_file_with(
    variable: &str,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<String, SecretError> {
    match (env(variable), env(&file_variable(variable))) {
        (Some(_), Some(_)) => Err(SecretError::Ambiguous),
        (Some(value), None) => value.into_string().map_err(|_| SecretError::Missing),
        (None, Some(path)) => read_file(Path::new(&path)),
        (None, None) => Err(SecretError::Missing),
    }
}

/// The variable that names a file for `variable`.
pub fn file_variable(variable: &str) -> String {
    format!("{variable}_FILE")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_path(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("secret-unit-fixtures")
            .join(name)
    }

    fn write_fixture(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = fixture_path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn files_lose_only_their_trailing_line_breaks() {
        let path = write_fixture("token-newline", b"  abc def \r\n\n");
        assert_eq!(read_file(&path).unwrap(), "  abc def ");
        let path = write_fixture("token-plain", b"abc");
        assert_eq!(read_file(&path).unwrap(), "abc");
        let path = write_fixture("token-large", &vec![b'a'; MAX_FILE_BYTES + 1]);
        assert_eq!(read_file(&path), Err(SecretError::TooLarge));
        let path = write_fixture("token-limit", &vec![b'a'; MAX_FILE_BYTES]);
        assert_eq!(read_file(&path).unwrap().len(), MAX_FILE_BYTES);
        let path = write_fixture("token-binary", &[0xff, 0xfe]);
        assert_eq!(read_file(&path), Err(SecretError::NotText));
        assert_eq!(
            read_file(&fixture_path("missing")),
            Err(SecretError::Unreadable)
        );
    }

    #[test]
    fn a_variable_or_its_file_supplies_the_value() {
        let file = write_fixture("token-env", b"from-file\n");
        let env = |set: &'static [(&'static str, bool)]| {
            let file = file.clone();
            move |name: &str| {
                set.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, is_file)| {
                        if *is_file {
                            file.clone().into_os_string()
                        } else {
                            OsString::from("from-env")
                        }
                    })
            }
        };
        assert_eq!(
            env_or_file_with("TOKEN", env(&[("TOKEN", false)])).unwrap(),
            "from-env"
        );
        assert_eq!(
            env_or_file_with("TOKEN", env(&[("TOKEN_FILE", true)])).unwrap(),
            "from-file"
        );
        assert_eq!(
            env_or_file_with("TOKEN", env(&[("TOKEN", false), ("TOKEN_FILE", true)])),
            Err(SecretError::Ambiguous)
        );
        assert_eq!(
            env_or_file_with("TOKEN", env(&[])),
            Err(SecretError::Missing)
        );
        assert_eq!(
            SecretError::Missing.code("header_environment_missing"),
            "header_environment_missing"
        );
        assert_eq!(
            SecretError::Ambiguous.code("header_environment_missing"),
            "environment_and_file_both_set"
        );
    }
}
