use std::fmt;

/// Why a request came to nothing. Its `Display` is the reason alone, as it goes after "Failed to
/// send message: ".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// The server answered and refused.
    Refused {
        /// The HTTP status: 403 is a missing permission, 404 something gone or not visible to us,
        /// 429 too many requests.
        status: u16,
        /// The answer's `code`, such as `invite_required` or `invalid_password`. Empty when the
        /// answer had none.
        code: String,
        /// The answer's `message`, or a sentence naming the status when it had none.
        message: String,
    },
    /// No answer: the server could not be reached, took too long, or closed the connection. During
    /// an upload that is also how a server ends one that is larger than it accepts.
    NoAnswer(String),
    /// It failed on this machine: a file that could not be read or written, or more bytes than
    /// were asked for.
    Local(String),
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RequestError::Refused { message, .. }
            | RequestError::NoAnswer(message)
            | RequestError::Local(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for RequestError {}
