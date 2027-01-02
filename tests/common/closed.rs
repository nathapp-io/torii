//! An address that refuses every connection.

/// A reserved port that no service has and that no system gives out. A port that
/// was free a moment ago will not do: another test can get it, and then answers.
pub const CLOSED_PORT: &str = "127.0.0.1:1009";
