//! Hashed identifiers. A rules payload with an `identifier_hash` marker lists the identifiers of
//! its context and segment rules as digests, so the identifier of the evaluating context is hashed
//! the same way before it is compared. Rollout bucketing is not affected: it always uses the raw
//! identifier.

use std::{borrow::Cow, cell::OnceCell, fmt::Write};

use sha2::{Digest, Sha256};

use crate::{context::Context, types::IdentifierHash};

/// The lowercase hex of the SHA-256 of the UTF-8 bytes of `salt`, a `:` and `identifier`.
///
/// The salt is used as the text it is: it is never decoded. The identifier is hashed as it was
/// given, with no trimming and no case folding.
pub(crate) fn digest(salt: &str, identifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(b":");
    hasher.update(identifier.as_bytes());

    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            // Writing to a `String` doesn't fail.
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// What the identifier of one context is compared as, for one evaluation.
///
/// The digest is made on the first rule that needs it, and then kept for the others.
pub(crate) struct Subject<'a> {
    context: &'a Context,
    marker: Option<&'a IdentifierHash>,
    resolved: OnceCell<Option<Cow<'a, str>>>,
}

impl<'a> Subject<'a> {
    pub(crate) fn new(context: &'a Context, marker: Option<&'a IdentifierHash>) -> Self {
        Self {
            context,
            marker,
            resolved: OnceCell::new(),
        }
    }

    /// Whether the identifiers of the rules are hashed.
    pub(crate) fn is_hashed(&self) -> bool {
        self.marker.is_some()
    }

    /// The identifier as the rules list it, or `None` when no context or segment rule can match
    /// the context: it has no identifier, or the marker is one this release can't use.
    ///
    /// Whether there is an identifier is decided on the raw one, before any hashing, so a
    /// missing or empty identifier is never hashed.
    pub(crate) fn identifier(&self) -> Option<&str> {
        self.resolved
            .get_or_init(|| {
                let raw = self
                    .context
                    .identifier
                    .as_deref()
                    .filter(|identifier| !identifier.is_empty())?;

                match self.marker {
                    None => Some(Cow::Borrowed(raw)),
                    Some(marker) => marker.usable().map(|salt| Cow::Owned(digest(salt, raw))),
                }
            })
            .as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The examples of the format document, and the first vectors of the parity suite.
    const SALT: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn digests_match_the_vectors_of_the_format() {
        for (identifier, expected) in [
            (
                "user-123",
                "713c00343f48e46d8df004d15f113adefc282f0ee4f911978ac1e5eee565dd63",
            ),
            (
                "alice@example.com",
                "b1e9eb041fcabf4b96691134e65f11b0d6b22a2783af6f57bb588e921671fe2a",
            ),
            (
                "Alice@example.com",
                "8604eedc393f685684a24591a7db2341900a115bf77872b0a38d2c4553c359de",
            ),
            (
                "jürgen-😀",
                "bc8f579e2970c047f464d0be6675fda9c079e6ecb9393065b8502fec30ecaa2b",
            ),
            (
                " user-123",
                "72e6d1fd45e32ea0a198ddcdf216ffaeddc9c6071e202c4fe746752ecc1f9da4",
            ),
        ] {
            assert_eq!(digest(SALT, identifier), expected, "{identifier:?}");
        }
    }

    #[test]
    fn the_salt_is_text_and_never_decoded() {
        // Both salts are valid hex, so a decoder would read them as bytes.
        assert_ne!(digest("00ff", "user-1"), digest("\u{0}\u{ff}", "user-1"));
        assert_ne!(digest("0123", "user-1"), digest("01234", "user-1"));
    }

    #[test]
    fn the_identifier_is_hashed_as_given() {
        assert_ne!(digest(SALT, "Alice"), digest(SALT, "alice"));
        assert_ne!(digest(SALT, " alice"), digest(SALT, "alice"));
    }

    fn user(identifier: Option<&str>) -> Context {
        let mut context = Context::new("user");
        context.identifier = identifier.map(str::to_owned);
        context
    }

    #[test]
    fn without_a_marker_the_identifier_is_compared_as_it_is() {
        let context = user(Some("user-123"));

        assert_eq!(Subject::new(&context, None).identifier(), Some("user-123"));
    }

    #[test]
    fn with_a_marker_the_identifier_is_its_digest() {
        let context = user(Some("user-123"));
        let marker = IdentifierHash::sha256(SALT);
        let subject = Subject::new(&context, Some(&marker));

        assert_eq!(
            subject.identifier(),
            Some("713c00343f48e46d8df004d15f113adefc282f0ee4f911978ac1e5eee565dd63")
        );
        assert!(subject.is_hashed());
    }

    #[test]
    fn a_missing_or_empty_identifier_is_never_hashed() {
        let marker = IdentifierHash::sha256(SALT);

        for identifier in [None, Some("")] {
            let context = user(identifier);

            assert_eq!(Subject::new(&context, None).identifier(), None);
            assert_eq!(Subject::new(&context, Some(&marker)).identifier(), None);
        }
    }

    #[test]
    fn a_marker_this_release_cannot_use_matches_nobody() {
        let context = user(Some("user-123"));
        let unusable = [
            IdentifierHash::default(),
            IdentifierHash::sha256(""),
            IdentifierHash {
                algorithm: Some("sha256".to_owned()),
                salt: None,
            },
            IdentifierHash {
                algorithm: None,
                salt: Some(SALT.to_owned()),
            },
            IdentifierHash {
                algorithm: Some("SHA256".to_owned()),
                salt: Some(SALT.to_owned()),
            },
            IdentifierHash {
                algorithm: Some("sha512".to_owned()),
                salt: Some(SALT.to_owned()),
            },
        ];

        for marker in &unusable {
            let subject = Subject::new(&context, Some(marker));

            assert_eq!(subject.identifier(), None, "{marker:?}");
            assert!(subject.is_hashed());
        }
    }
}
