//! Whether a picture an activity made can be shared to its room's channel, and the answers its
//! bundle understands.

use std::fmt;

/// What the server takes in a message (`GET /server`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadLimits {
    pub attachment_bytes: u64,
    pub message_upload_bytes: u64,
}

/// Why an export did not happen, as the bundle is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportError {
    /// The user closed the save dialog.
    Canceled,
    TooLarge,
    Failed,
    NotConnected,
}

impl ExportError {
    /// As the `error` of the bridge's `export` answer.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Canceled => "canceled",
            Self::TooLarge => "export_too_large",
            Self::Failed => "export_failed",
            Self::NotConnected => "not_connected",
        }
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a picture of `size` bytes can be shared as a message's only attachment. `limits` is
/// None while there is no server to share it to.
pub fn check_share(size: usize, limits: Option<UploadLimits>) -> Result<(), ExportError> {
    let limits = limits.ok_or(ExportError::NotConnected)?;
    if size as u64 > limits.attachment_bytes.min(limits.message_upload_bytes) {
        return Err(ExportError::TooLarge);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_checks_that_there_is_a_server_then_both_of_its_limits() {
        const SIZE: usize = 11;
        let check = |attachment_bytes, message_upload_bytes| {
            let limits = UploadLimits {
                attachment_bytes,
                message_upload_bytes,
            };
            check_share(SIZE, Some(limits))
        };
        assert_eq!(check_share(SIZE, None), Err(ExportError::NotConnected));
        assert_eq!(check(26_214_400, 104_857_600), Ok(()));
        assert_eq!(check(10, 104_857_600), Err(ExportError::TooLarge));
        assert_eq!(check(26_214_400, 10), Err(ExportError::TooLarge));
        assert_eq!(check(11, 11), Ok(()));
    }

    #[test]
    fn an_error_is_told_to_the_bundle_by_its_code() {
        let codes = [
            ExportError::Canceled,
            ExportError::TooLarge,
            ExportError::Failed,
            ExportError::NotConnected,
        ]
        .map(ExportError::as_str);
        assert_eq!(
            codes,
            [
                "canceled",
                "export_too_large",
                "export_failed",
                "not_connected"
            ]
        );
    }
}
