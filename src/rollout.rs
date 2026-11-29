use crate::errors::{Result, ZenmanageError};

/// Computes deterministic CRC32B hash values for percentage rollouts.
pub fn crc32b(input: &str) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(input.as_bytes());
    hasher.finalize()
}

/// Returns true when the context identifier belongs to the rollout bucket.
pub fn is_in_bucket(salt: &str, context_identifier: Option<&str>, percentage: u8) -> Result<bool> {
    if percentage > 100 {
        return Err(ZenmanageError::Evaluation(
            "percentage must be between 0 and 100".to_owned(),
        ));
    }

    let Some(identifier) = context_identifier else {
        return Ok(false);
    };
    if identifier.is_empty() {
        return Ok(false);
    }

    let hash_input = format!("{salt}:{identifier}");
    let bucket = crc32b(&hash_input) % 100;
    Ok(bucket < percentage as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_for_same_inputs() {
        let a = is_in_bucket("abcd", Some("user-1"), 25).expect("bucket");
        let b = is_in_bucket("abcd", Some("user-1"), 25).expect("bucket");
        assert_eq!(a, b);
    }

    #[test]
    fn none_identifier_is_not_in_bucket() {
        let result = is_in_bucket("abcd", None, 99).expect("bucket");
        assert!(!result);
    }

    #[test]
    fn matches_the_buckets_the_other_sdks_compute() {
        // `crc32b(salt:identifier) % 100`, including a non-ASCII identifier,
        // which is hashed as UTF-8.
        for (identifier, bucket) in [
            ("ctx-beta", 3),
            ("ctx-alpha", 54),
            ("user-é", 49),
            ("用户-1", 98),
        ] {
            assert_eq!(crc32b(&format!("abc123:{identifier}")) % 100, bucket);
        }
    }

    #[test]
    fn percentage_boundaries() {
        assert!(!is_in_bucket("abc123", Some("ctx-beta"), 3).expect("bucket"));
        assert!(is_in_bucket("abc123", Some("ctx-beta"), 4).expect("bucket"));
        assert!(!is_in_bucket("abc123", Some("ctx-beta"), 0).expect("bucket"));
        assert!(!is_in_bucket("abc123", Some(""), 100).expect("bucket"));
        assert!(is_in_bucket("abc123", Some("ctx-beta"), 101).is_err());
    }

    #[test]
    fn full_rollout_includes_everyone_with_id() {
        let result = is_in_bucket("abcd", Some("any-user"), 100).expect("bucket");
        assert!(result);
    }
}
