//! Small helpers for git2 0.21 string accessors which return `Result`s.

pub trait StrExt {
    /// Converts to an owned String (empty on error / none).
    fn s(self) -> String;
    /// Converts to an optional owned String.
    fn opt(self) -> Option<String>;
}

impl StrExt for Result<&str, git2::Error> {
    fn s(self) -> String {
        self.unwrap_or_default().to_string()
    }
    fn opt(self) -> Option<String> {
        self.ok().map(|s| s.to_string())
    }
}

impl StrExt for Result<Option<&str>, git2::Error> {
    fn s(self) -> String {
        self.ok().flatten().unwrap_or_default().to_string()
    }
    fn opt(self) -> Option<String> {
        self.ok().flatten().map(|s| s.to_string())
    }
}

impl StrExt for Option<&str> {
    fn s(self) -> String {
        self.unwrap_or_default().to_string()
    }
    fn opt(self) -> Option<String> {
        self.map(|s| s.to_string())
    }
}
