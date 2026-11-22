// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{value:?} is not a valid {kind}: {reason}")]
pub struct NameError {
    pub kind: &'static str,
    pub value: String,
    pub reason: String,
}

/// Lowercase letters, digits and inner hyphens, starting and ending with a
/// letter or a digit, as in a Kubernetes namespace name.
fn check_label(kind: &'static str, value: &str, max: usize) -> Result<(), NameError> {
    let reason = if value.is_empty() {
        Some("it is empty".to_owned())
    } else if value.len() > max {
        Some(format!("it is longer than {max} characters"))
    } else if !value
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        Some("only lowercase letters, digits and '-' are allowed".to_owned())
    } else if value.starts_with('-') || value.ends_with('-') {
        Some("it must start and end with a letter or a digit".to_owned())
    } else {
        None
    };
    match reason {
        Some(reason) => Err(NameError {
            kind,
            value: value.to_owned(),
            reason,
        }),
        None => Ok(()),
    }
}

/// The name of a cluster, a team, a workload or a scenario.
///
/// Names become parts of Kubernetes object names, so they follow the rules
/// of a DNS label: at most 63 lowercase letters, digits and inner hyphens.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Name(String);

impl Name {
    pub const MAX: usize = 63;

    pub fn new(value: impl Into<String>) -> Result<Self, NameError> {
        let value = value.into();
        check_label("name", &value, Self::MAX)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The identifier of a decision or of a changelog entry.
///
/// The same characters as a [`Name`], up to 128 of them, so that an
/// identifier can carry a timestamp and a short description.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Id(String);

impl Id {
    pub const MAX: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, NameError> {
        let value = value.into();
        check_label("identifier", &value, Self::MAX)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

macro_rules! string_newtype {
    ($t:ty) => {
        impl TryFrom<String> for $t {
            type Error = NameError;
            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl From<$t> for String {
            fn from(value: $t) -> Self {
                value.0
            }
        }

        impl std::str::FromStr for $t {
            type Err = NameError;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::new(value)
            }
        }

        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $t {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

string_newtype!(Name);
string_newtype!(Id);

macro_rules! label_schema {
    ($t:ty, $max:expr, $description:expr) => {
        impl schemars::JsonSchema for $t {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                stringify!($t).into()
            }

            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({
                    "type": "string",
                    "pattern": "^[a-z0-9]([-a-z0-9]*[a-z0-9])?$",
                    "maxLength": $max,
                    "description": $description,
                })
            }
        }
    };
}

label_schema!(
    Name,
    Name::MAX,
    "Lowercase letters, digits and inner hyphens, as in a Kubernetes namespace."
);
label_schema!(
    Id,
    Id::MAX,
    "Lowercase letters, digits and inner hyphens, up to 128 characters."
);

#[cfg(test)]
mod tests {
    use serde::de::value::{Error, StringDeserializer};

    use super::*;

    #[test]
    fn names_follow_dns_label_rules() {
        for ok in ["lab", "growth", "a", "release-notes", "team-2", "0day"] {
            assert!(Name::new(ok).is_ok(), "{ok} should be valid");
        }
        let long = "a".repeat(64);
        for bad in [
            "",
            "Lab",
            "-lab",
            "lab-",
            "la_b",
            "la.b",
            "la b",
            long.as_str(),
        ] {
            assert!(Name::new(bad).is_err(), "{bad:?} should be invalid");
        }
    }

    #[test]
    fn ids_allow_128_characters() {
        assert!(Id::new("a".repeat(128)).is_ok());
        assert!(Id::new("a".repeat(129)).is_err());
        assert!(Id::new("20261120t070003-build-platform").is_ok());
    }

    #[test]
    fn names_are_validated_when_deserialized() {
        let parse = |s: &str| Name::deserialize(StringDeserializer::<Error>::new(s.to_owned()));
        assert_eq!(parse("growth").unwrap().as_str(), "growth");
        let err = parse("Growth").unwrap_err().to_string();
        assert!(err.contains("only lowercase letters"), "{err}");
    }
}
