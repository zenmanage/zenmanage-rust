use thiserror::Error;

/// Error type for all Zenmanage SDK operations.
#[derive(Debug, Error)]
pub enum ZenmanageError {
    #[error("configuration error: {0}")]
    Configuration(String),

    #[error("evaluation error: {0}")]
    Evaluation(String),

    #[error("failed to fetch rules: {message}")]
    FetchRules {
        message: String,
        status_code: Option<u16>,
    },

    #[error("invalid rules payload: {0}")]
    InvalidRules(String),

    #[error("cache error: {0}")]
    Cache(String),

    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, ZenmanageError>;
