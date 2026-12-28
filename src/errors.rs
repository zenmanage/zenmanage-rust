use thiserror::Error;

/// Error type for all Zenmanage SDK operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ZenmanageError {
    /// The SDK was configured incorrectly.
    #[error("configuration error: {0}")]
    Configuration(String),

    /// A flag couldn't be evaluated, for example because it doesn't exist and has no default.
    #[error("evaluation error: {0}")]
    Evaluation(String),

    /// The rules couldn't be fetched.
    #[error("failed to fetch rules: {message}")]
    FetchRules {
        /// What went wrong.
        message: String,
        /// The HTTP status, when the API answered.
        status_code: Option<u16>,
    },

    /// The API returned something that couldn't be read.
    #[error("invalid rules payload: {0}")]
    InvalidRules(String),

    /// A cache backend failed.
    #[error("cache error: {0}")]
    Cache(String),

    /// A request couldn't be sent or its response couldn't be read.
    #[error("network error: {0}")]
    Network(String),

    /// JSON couldn't be written or read.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// A file couldn't be read or written.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl ZenmanageError {
    /// The same error once more, for another caller that waited for the same load. The errors of
    /// other crates can't be cloned, so theirs keep only the message.
    pub(crate) fn duplicate(&self) -> Self {
        match self {
            Self::Configuration(message) => Self::Configuration(message.clone()),
            Self::Evaluation(message) => Self::Evaluation(message.clone()),
            Self::FetchRules {
                message,
                status_code,
            } => Self::FetchRules {
                message: message.clone(),
                status_code: *status_code,
            },
            Self::InvalidRules(message) => Self::InvalidRules(message.clone()),
            Self::Cache(message) => Self::Cache(message.clone()),
            Self::Network(message) => Self::Network(message.clone()),
            Self::Serialization(error) => {
                Self::Serialization(<serde_json::Error as serde::de::Error>::custom(error))
            }
            Self::Io(error) => Self::Io(std::io::Error::new(error.kind(), error.to_string())),
        }
    }
}

/// The result type returned by the SDK.
pub type Result<T> = std::result::Result<T, ZenmanageError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duplicate_says_the_same() {
        let text = || "why".to_owned();
        for error in [
            ZenmanageError::Configuration(text()),
            ZenmanageError::Evaluation(text()),
            ZenmanageError::FetchRules {
                message: text(),
                status_code: Some(503),
            },
            ZenmanageError::InvalidRules(text()),
            ZenmanageError::Cache(text()),
            ZenmanageError::Network(text()),
            serde_json::from_str::<u8>("[1").unwrap_err().into(),
            std::io::Error::new(std::io::ErrorKind::TimedOut, "why").into(),
        ] {
            let duplicate = error.duplicate();

            assert_eq!(duplicate.to_string(), error.to_string());
            assert_eq!(
                std::mem::discriminant(&duplicate),
                std::mem::discriminant(&error)
            );
        }
    }
}
