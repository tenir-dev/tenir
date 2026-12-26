// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Small value types that record files share. Each is validated when it is
//! parsed and keeps the text it was written as.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Implements `Display`, `Serialize` and a string `Deserialize` for a type
/// with a `parse(&str) -> Result<Self, String>` and a `text` field.
macro_rules! text_value {
    ($t:ident) => {
        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.text)
            }
        }

        impl Serialize for $t {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.text)
            }
        }

        impl std::str::FromStr for $t {
            type Err = String;
            fn from_str(text: &str) -> Result<Self, String> {
                Self::parse(text)
            }
        }
    };
}

macro_rules! string_deserialize {
    ($t:ident) => {
        impl<'de> Deserialize<'de> for $t {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let text = String::deserialize(d)?;
                Self::parse(&text).map_err(serde::de::Error::custom)
            }
        }
    };
}

macro_rules! string_schema {
    ($t:ident, $pattern:expr, $description:expr) => {
        impl JsonSchema for $t {
            fn schema_name() -> Cow<'static, str> {
                stringify!($t).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "pattern": $pattern,
                    "description": $description,
                })
            }
        }
    };
}

/// Whether a value can stand in YAML as it is, as a value and nothing more:
/// no line break, no quote, no comment, no flow collection's brackets, no
/// anchor, alias, tag or block indicator, and no ": " that would start a
/// mapping. A comma stays allowed, as a list's separator. No value that a
/// pack's templates write, or that the charter passes on, writes YAML.
pub fn is_plain(text: &str) -> bool {
    !text.contains(": ")
        && !text.ends_with(':')
        && !text.contains([
            '\n', '\r', '"', '\'', '#', '{', '}', '[', ']', '&', '*', '!', '|', '>', '%', '`',
        ])
}

/// Whether a value that a template writes as a JSON string, with
/// `tojson`, can stand there as itself: [`is_plain`]'s rule, but `&`, `%`,
/// `#` and `'` are allowed, since a JSON string holds them as they are. So an
/// endpoint with a query string passes.
pub fn is_plain_quoted(text: &str) -> bool {
    is_plain(&text.replace(['&', '%', '#', '\''], ""))
}

/// Whether `key` is one of Agent Substrate's installer settings that a
/// charter may pass on: one of the `storage.` group, such as
/// `storage.snapshotLocation`, or `gcp.projectID`, which the email of the
/// transfer account on GCS is built in. No other setting: the rest decide
/// what the installer runs and who may reach it.
pub fn is_storage_setting(key: &str) -> bool {
    key == "gcp.projectID"
        || key.strip_prefix("storage.").is_some_and(|name| {
            name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
                && name.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// Whether `name` is an environment variable's name: letters, digits and
/// `_`, not starting with a digit.
pub fn is_environment_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Whether `key` can be a key of a Kubernetes Secret: letters, digits, `-`,
/// `_` and `.`, and not dots alone.
pub fn is_secret_key(key: &str) -> bool {
    key.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && key.bytes().any(|b| b != b'.')
}

/// Why a variable of the object-store plugin's environment may not have
/// this name, which the charter and a ConfigMap hold in the clear: one that
/// looks like a credential belongs in the Secret the charter names, and one
/// that changes how programs load is no store's setting.
pub fn plugin_variable_problem(name: &str) -> Option<&'static str> {
    let upper = name.to_ascii_uppercase();
    if upper.starts_with("LD_") || upper.starts_with("DYLD_") {
        return Some("changes how the plugin's programs load, which no store's setting does");
    }
    let credential = [
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "PRIVATE_KEY",
        "ACCESS_KEY",
        "SESSION_TOKEN",
    ]
    .iter()
    .any(|word| upper.contains(word))
        || upper.ends_with("_TOKEN")
        || upper.ends_with("_KEY");
    credential.then_some(
        "looks like a credential, which goes in the Secret that secret names, never in the record",
    )
}

/// A Kubernetes resource quantity such as `4`, `500m`, `1.5` or `8Gi`.
///
/// Two quantities are equal when they denote the same amount, so `1` equals
/// `1000m`.
#[derive(Debug, Clone)]
pub struct Quantity {
    text: String,
    millis: u128,
}

impl Quantity {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a quantity such as 4, 500m or 8Gi");
        let split = text
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(text.len());
        let (number, suffix) = text.split_at(split);
        let (num, den): (u128, u128) = match suffix {
            "" => (1, 1),
            "m" => (1, 1000),
            "k" => (1_000, 1),
            "M" => (1_000_000, 1),
            "G" => (1_000_000_000, 1),
            "T" => (1_000_000_000_000, 1),
            "P" => (1_000_000_000_000_000, 1),
            "E" => (1_000_000_000_000_000_000, 1),
            "Ki" => (1 << 10, 1),
            "Mi" => (1 << 20, 1),
            "Gi" => (1 << 30, 1),
            "Ti" => (1 << 40, 1),
            "Pi" => (1 << 50, 1),
            "Ei" => (1 << 60, 1),
            _ => return Err(not()),
        };
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        if whole.is_empty() && fraction.is_empty() || fraction.contains('.') {
            return Err(not());
        }
        let digits = format!("{whole}{fraction}");
        let value: u128 = digits.parse().map_err(|_| not())?;
        let scale = 10u128
            .checked_pow(u32::try_from(fraction.len()).map_err(|_| not())?)
            .ok_or_else(not)?;
        let scaled = value
            .checked_mul(num)
            .and_then(|v| v.checked_mul(1000))
            .ok_or_else(|| format!("{text:?} is too large"))?;
        let divisor = scale * den;
        if scaled % divisor != 0 {
            return Err(format!("{text:?} is more precise than a thousandth"));
        }
        Ok(Self {
            text: text.to_owned(),
            millis: scaled / divisor,
        })
    }

    /// The amount in thousandths: millicores for CPU, millibytes for memory.
    pub fn millis(&self) -> u128 {
        self.millis
    }

    /// An amount of memory from MiB, in Gi where that is a whole number.
    pub fn of_mi(mi: u64) -> Self {
        let text = if mi.is_multiple_of(1_024) {
            format!("{}Gi", mi / 1_024)
        } else {
            format!("{mi}Mi")
        };
        Self {
            text,
            millis: u128::from(mi) * (1 << 20) * 1_000,
        }
    }

    /// An amount of memory in whole MiB, rounded down.
    pub fn whole_mi(&self) -> u64 {
        u64::try_from(self.millis / 1000 / (1 << 20)).unwrap_or(u64::MAX)
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl PartialEq for Quantity {
    fn eq(&self, other: &Self) -> bool {
        self.millis == other.millis
    }
}

impl Eq for Quantity {}

impl PartialOrd for Quantity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Quantity {
    fn cmp(&self, other: &Self) -> Ordering {
        self.millis.cmp(&other.millis)
    }
}

impl Hash for Quantity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.millis.hash(state);
    }
}

text_value!(Quantity);

impl<'de> Deserialize<'de> for Quantity {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Whole(u64),
            Fraction(f64),
        }
        let text = match Raw::deserialize(d)? {
            Raw::Text(text) => text,
            Raw::Whole(n) => n.to_string(),
            Raw::Fraction(f) => f.to_string(),
        };
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Quantity {
    fn schema_name() -> Cow<'static, str> {
        "Quantity".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "A Kubernetes quantity such as 4, 500m or 8Gi.",
            "anyOf": [
                { "type": "string", "pattern": "^[0-9]*\\.?[0-9]+(m|k|M|G|T|P|E|Ki|Mi|Gi|Ti|Pi|Ei)?$" },
                { "type": "number", "minimum": 0 }
            ]
        })
    }
}

/// A length of time such as `90s`, `10m`, `72h`, `3d` or `1h30m`.
#[derive(Debug, Clone)]
pub struct Duration {
    text: String,
    seconds: u64,
}

impl Duration {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a duration such as 90s, 10m, 72h or 1h30m");
        if text.is_empty() {
            return Err(not());
        }
        let mut seconds: u64 = 0;
        let mut rest = text;
        while !rest.is_empty() {
            let digits = rest.find(|c: char| !c.is_ascii_digit()).ok_or_else(not)?;
            if digits == 0 {
                return Err(not());
            }
            let n: u64 = rest[..digits].parse().map_err(|_| not())?;
            let unit = match rest.as_bytes()[digits] {
                b's' => 1,
                b'm' => 60,
                b'h' => 3600,
                b'd' => 86_400,
                _ => return Err(not()),
            };
            seconds = n
                .checked_mul(unit)
                .and_then(|v| seconds.checked_add(v))
                .ok_or_else(|| format!("{text:?} is too long"))?;
            rest = &rest[digits + 1..];
        }
        Ok(Self {
            text: text.to_owned(),
            seconds,
        })
    }

    pub fn seconds(&self) -> u64 {
        self.seconds
    }
}

impl PartialEq for Duration {
    fn eq(&self, other: &Self) -> bool {
        self.seconds == other.seconds
    }
}

impl Eq for Duration {}

text_value!(Duration);
string_deserialize!(Duration);
string_schema!(
    Duration,
    "^([0-9]+[smhd])+$",
    "A length of time such as 90s, 10m, 72h or 1h30m."
);

/// How long one answer of a service may take, such as `300ms`, `2s` or
/// `1m30s`: a [`Duration`] that also counts in thousandths of a second.
#[derive(Debug, Clone)]
pub struct AnswerTime {
    text: String,
    millis: u64,
}

impl AnswerTime {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a time such as 300ms, 2s or 1m30s");
        let long = || format!("{text:?} is too long");
        let mut millis: u64 = 0;
        let mut rest = text;
        while !rest.is_empty() {
            let digits = rest.find(|c: char| !c.is_ascii_digit()).ok_or_else(not)?;
            let count: u64 = rest[..digits].parse().map_err(|_| not())?;
            rest = &rest[digits..];
            // `ms` first: it begins as minutes do.
            let (unit, after) = [
                ("ms", 1),
                ("s", 1_000),
                ("m", 60_000),
                ("h", 3_600_000),
                ("d", 86_400_000),
            ]
            .into_iter()
            .find_map(|(letters, unit)| Some((unit, rest.strip_prefix(letters)?)))
            .ok_or_else(not)?;
            millis = count
                .checked_mul(unit)
                .and_then(|more| millis.checked_add(more))
                .ok_or_else(long)?;
            rest = after;
        }
        if text.is_empty() {
            return Err(not());
        }
        Ok(Self {
            text: text.to_owned(),
            millis,
        })
    }

    pub fn millis(&self) -> u64 {
        self.millis
    }
}

impl PartialEq for AnswerTime {
    fn eq(&self, other: &Self) -> bool {
        self.millis == other.millis
    }
}

impl Eq for AnswerTime {}

text_value!(AnswerTime);
string_deserialize!(AnswerTime);
string_schema!(
    AnswerTime,
    "^([0-9]+(ms|[smhd]))+$",
    "How long one answer may take, such as 300ms, 2s or 1m30s."
);

/// A calendar date written as `YYYY-MM-DD`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    text: String,
}

impl Date {
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a date written as YYYY-MM-DD");
        let b = text.as_bytes();
        if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
            return Err(not());
        }
        let num = |s: &str| s.parse::<u32>().map_err(|_| not());
        let (year, month, day) = (num(&text[..4])?, num(&text[5..7])?, num(&text[8..])?);
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return Err(not()),
        };
        if day == 0 || day > days {
            return Err(not());
        }
        Ok(Self {
            text: text.to_owned(),
        })
    }
}

text_value!(Date);
string_deserialize!(Date);
string_schema!(
    Date,
    "^[0-9]{4}-[0-9]{2}-[0-9]{2}$",
    "A date written as YYYY-MM-DD."
);

/// A network host that a workload may reach, such as `api.github.com`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Host {
    text: String,
}

impl Host {
    pub fn parse(text: &str) -> Result<Self, String> {
        let valid = !text.is_empty()
            && text.len() <= 253
            && text.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && !label.starts_with('-')
                    && !label.ends_with('-')
            });
        if valid {
            Ok(Self {
                text: text.to_owned(),
            })
        } else {
            Err(format!(
                "{text:?} is not a host name such as api.github.com: lowercase, no scheme, no port, no path"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(Host);
string_deserialize!(Host);
string_schema!(
    Host,
    "^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$",
    "A host name such as api.github.com."
);

/// A Slack channel by its id, such as `C0123456789`: what Slack shows in a
/// channel's details, not the channel's name, which can change.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlackChannel {
    text: String,
}

impl SlackChannel {
    pub fn parse(text: &str) -> Result<Self, String> {
        let valid = (9..=21).contains(&text.len())
            && text.starts_with(['C', 'G'])
            && text
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        if valid {
            Ok(Self {
                text: text.to_owned(),
            })
        } else {
            Err(format!(
                "{text:?} is not a Slack channel's id such as C0123456789: the id from the channel's details, not its name"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(SlackChannel);
string_deserialize!(SlackChannel);
string_schema!(
    SlackChannel,
    "^[CG][A-Z0-9]{8,20}$",
    "A Slack channel's id such as C0123456789."
);

/// Where people open the console, such as `https://tenir.example.com`: an
/// HTTPS address that ops' ingress serves, or HTTP on the machine's own
/// address, such as `http://127.0.0.1:8070`, for a port-forward. It is an
/// origin alone, with no path: GitHub sends people back to its
/// `/github/callback`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConsoleAddress {
    text: String,
}

impl ConsoleAddress {
    pub fn parse(text: &str) -> Result<Self, String> {
        let wrong = |why: &str| {
            Err(format!(
                "{text:?} is not the console's address: {why}. Give https://<host>, or http://127.0.0.1:<port> for a port-forward"
            ))
        };
        let origin = text.strip_suffix('/').unwrap_or(text);
        let (secure, rest) = if let Some(rest) = origin.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = origin.strip_prefix("http://") {
            (false, rest)
        } else {
            return wrong("it is neither https:// nor http://");
        };
        if rest.contains(['/', '?', '#', '@']) {
            return wrong(
                "it has a path, a query or a user, and the console is an address of its own",
            );
        }
        let (host, port) = match rest.rsplit_once(':') {
            Some((host, port)) if !host.ends_with(':') && !port.contains(']') => (host, Some(port)),
            _ => (rest, None),
        };
        if let Some(port) = port
            && !matches!(port.parse::<u16>(), Ok(p) if p > 0 && port.len() <= 5 && !port.starts_with('0'))
        {
            return wrong("its port is not a number from 1 to 65535");
        }
        let local = matches!(host, "127.0.0.1" | "localhost" | "[::1]");
        if !secure && !local {
            return wrong("HTTP is only for this machine's own address, through a port-forward");
        }
        let label = |l: &str| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        if !local && (host.len() > 253 || !host.split('.').all(label)) {
            return wrong("its host is not a host name in lower case, such as tenir.example.com");
        }
        Ok(Self {
            text: text.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The address without a trailing slash.
    pub fn origin(&self) -> &str {
        self.text.strip_suffix('/').unwrap_or(&self.text)
    }

    /// Whether people reach it over HTTPS.
    pub fn is_secure(&self) -> bool {
        self.text.starts_with("https://")
    }

    /// Where GitHub sends people back once they have signed in.
    pub fn callback(&self) -> String {
        format!("{}/github/callback", self.origin())
    }
}

text_value!(ConsoleAddress);
string_deserialize!(ConsoleAddress);
string_schema!(
    ConsoleAddress,
    "^(https://[a-z0-9]([-a-z0-9]*[a-z0-9])?(\\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*|http://(127\\.0\\.0\\.1|localhost|\\[::1\\]))(:[1-9][0-9]{0,4})?/?$",
    "Where people open the console: `https://` and a host, or `http://127.0.0.1` and a port for a port-forward."
);

/// Where an S3-compatible object store answers, such as
/// `https://objects.example.com` or, for a store in the cluster,
/// `http://minio.storage.svc:9000`: `https://` or `http://`, a host and an
/// optional port, with no path, query or user.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StorageEndpoint {
    text: String,
}

impl StorageEndpoint {
    pub fn parse(text: &str) -> Result<Self, String> {
        let wrong = |why: &str| {
            Err(format!(
                "{text:?} is not an object store's endpoint: {why}. Give https://<host>, or http://<host>:<port>"
            ))
        };
        let origin = text.strip_suffix('/').unwrap_or(text);
        let Some(rest) = origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"))
        else {
            return wrong("it is neither https:// nor http://");
        };
        if rest.contains(['/', '?', '#', '@']) {
            return wrong("it has a path, a query or a user");
        }
        let (host, port) = match rest.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, Some(port)),
            _ => (rest, None),
        };
        if let Some(port) = port
            && !matches!(port.parse::<u16>(), Ok(p) if p > 0 && port.len() <= 5 && !port.starts_with('0'))
        {
            return wrong("its port is not a number from 1 to 65535");
        }
        let label = |l: &str| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        if host.len() > 253 || !host.split('.').all(label) {
            return wrong("its host is not a host name in lower case or an IPv4 address");
        }
        Ok(Self {
            text: origin.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(StorageEndpoint);
string_deserialize!(StorageEndpoint);
string_schema!(
    StorageEndpoint,
    "^https?://[a-z0-9]([-a-z0-9]*[a-z0-9])?(\\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*(:[1-9][0-9]{0,4})?/?$",
    "Where an S3-compatible object store answers: `https://` or `http://`, a host and an optional port."
);

/// An S3 bucket's name, such as `acme-ate-snapshots`: 3 to 63 lower-case
/// letters, digits, dots and hyphens, starting and ending with a letter or
/// a digit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BucketName {
    text: String,
}

impl BucketName {
    pub fn parse(text: &str) -> Result<Self, String> {
        let edge = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let ok = (3..=63).contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
            && edge(text.as_bytes().first())
            && edge(text.as_bytes().last())
            && !text.contains("..");
        if ok {
            Ok(Self {
                text: text.to_owned(),
            })
        } else {
            Err(format!(
                "{text:?} is not a bucket's name: 3 to 63 lower-case letters, digits, dots and hyphens, starting and ending with a letter or a digit"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(BucketName);
string_deserialize!(BucketName);
string_schema!(
    BucketName,
    "^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$",
    "An S3 bucket's name."
);

/// An object store's region, such as `us-east-1` or `auto`: lower-case
/// letters, digits and hyphens.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StorageRegion {
    text: String,
}

impl StorageRegion {
    pub fn parse(text: &str) -> Result<Self, String> {
        let ok = (1..=64).contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if ok {
            Ok(Self {
                text: text.to_owned(),
            })
        } else {
            Err(format!(
                "{text:?} is not a region: lower-case letters, digits and hyphens, such as us-east-1"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(StorageRegion);
string_deserialize!(StorageRegion);
string_schema!(
    StorageRegion,
    "^[a-z0-9-]{1,64}$",
    "An object store's region, such as `us-east-1`."
);

/// A path on the cluster's nodes, such as `/etc/kubernetes/credentials.yaml`:
/// absolute, of letters, digits, `.`, `_`, `-` and `/`, with no `.` or `..`
/// part. A trailing slash is dropped.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodePath {
    text: String,
}

impl NodePath {
    pub fn parse(text: &str) -> Result<Self, String> {
        let path = text.strip_suffix('/').unwrap_or(text);
        let part = |p: &str| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        };
        let ok = path
            .strip_prefix('/')
            .is_some_and(|rest| rest.split('/').all(part));
        if ok {
            Ok(Self {
                text: path.to_owned(),
            })
        } else {
            Err(format!(
                "{text:?} is not a path on the nodes: give an absolute path of letters, digits, '.', '_', '-' and '/', with no '.' or '..' part"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(NodePath);
string_deserialize!(NodePath);
string_schema!(
    NodePath,
    "^(/[A-Za-z0-9._-]+)+/?$",
    "An absolute path on the cluster's nodes."
);

/// The name of a Kubernetes StorageClass, such as `standard-rwo`: at most 253
/// lowercase letters, digits, `-` and `.`, starting and ending with a letter
/// or a digit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StorageClassName {
    text: String,
}

impl StorageClassName {
    pub fn parse(text: &str) -> Result<Self, String> {
        let edge = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let valid = text.len() <= 253
            && edge(text.as_bytes().first())
            && edge(text.as_bytes().last())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
        if valid {
            Ok(Self {
                text: text.to_owned(),
            })
        } else {
            Err(format!(
                "{text:?} is not the name of a StorageClass, such as standard-rwo: lowercase letters, digits, '-' and '.'"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(StorageClassName);
string_deserialize!(StorageClassName);
string_schema!(
    StorageClassName,
    "^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$",
    "The name of a Kubernetes StorageClass."
);

/// Whether `key` is the name of a Kubernetes label: at most 63 letters,
/// digits, `-`, `_` and `.`, starting and ending with a letter or a digit,
/// after a DNS name and a `/` where it has them.
pub fn is_label_key(key: &str) -> bool {
    let (prefix, name) = match key.split_once('/') {
        Some((prefix, name)) => (Some(prefix), name),
        None => (None, key),
    };
    prefix.is_none_or(|p| StorageClassName::parse(p).is_ok())
        && !name.is_empty()
        && is_label_value(name)
}

/// Whether `value` is the value of a Kubernetes label: nothing, or at most 63
/// letters, digits, `-`, `_` and `.`, starting and ending with a letter or a
/// digit.
pub fn is_label_value(value: &str) -> bool {
    let edge = |b: Option<&u8>| b.is_none_or(u8::is_ascii_alphanumeric);
    value.len() <= 63
        && edge(value.as_bytes().first())
        && edge(value.as_bytes().last())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Where the cluster's Prometheus answers, such as
/// `http://prometheus.monitoring.svc:9090`: `https://` or `http://`, a host,
/// an optional port and the path it is served under, if it has one. A
/// trailing slash is dropped.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PrometheusAddress {
    text: String,
}

impl PrometheusAddress {
    pub fn parse(text: &str) -> Result<Self, String> {
        let wrong = |why: &str| {
            Err(format!(
                "{text:?} is not the address of a Prometheus: {why}. Give http://<host>:<port>, or https://<host>, such as http://prometheus.monitoring.svc:9090"
            ))
        };
        let address = text.strip_suffix('/').unwrap_or(text);
        let Some((scheme, rest)) = address
            .split_once("://")
            .filter(|(scheme, _)| matches!(*scheme, "http" | "https"))
        else {
            return wrong("it is neither http:// nor https://");
        };
        if rest.contains('@') {
            // The address is left out: a refusal is published on the change.
            return Err("it holds a user or a password, which never go in the record: give the address alone, such as http://prometheus.monitoring.svc:9090".into());
        }
        if rest.contains(['?', '#']) {
            return wrong("something follows its path");
        }
        let (origin, path) = rest.split_once('/').unwrap_or((rest, ""));
        if let Err(why) = StorageEndpoint::parse(&format!("{scheme}://{origin}")) {
            return wrong(if why.contains("its port") {
                "its port is not a number from 1 to 65535"
            } else {
                "its host is not a host name in lower case or an IPv4 address"
            });
        }
        if !path.is_empty() && NodePath::parse(&format!("/{path}")).is_err() {
            return wrong("its path holds something else than letters, digits, '.', '_' and '-'");
        }
        Ok(Self {
            text: address.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(PrometheusAddress);
string_deserialize!(PrometheusAddress);
string_schema!(
    PrometheusAddress,
    "^https?://[a-z0-9]([-a-z0-9]*[a-z0-9])?(\\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*(:[1-9][0-9]{0,4})?(/[A-Za-z0-9._-]+)*/?$",
    "Where the cluster's Prometheus answers, such as `http://prometheus.monitoring.svc:9090`."
);

/// Where a model's files are: `hf://owner/model` on Hugging Face, with a
/// revision after a colon, `s3://bucket/folder` in an object store, or
/// `pvc://claim/folder` in a volume of the team's models. A trailing slash is
/// dropped.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelSource {
    text: String,
}

impl ModelSource {
    const HUGGING_FACE: &'static str = "hf://";
    const VOLUME: &'static str = "pvc://";

    pub fn parse(text: &str) -> Result<Self, String> {
        let not = |why: &str| Err(format!("{text:?} is not where a model is: {why}"));
        let source = text.strip_suffix('/').unwrap_or(text);
        let folder = |path: &str| {
            path.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'=' | b'+')
                    })
            })
        };
        if let Some(rest) = source.strip_prefix(Self::HUGGING_FACE) {
            let (repository, revision) = match rest.split_once(':') {
                Some((repository, revision)) => (repository, Some(revision)),
                None => (rest, None),
            };
            let named = |part: &str| {
                let edge =
                    |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
                part.len() <= 96
                    && edge(part.as_bytes().first())
                    && edge(part.as_bytes().last())
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                    && !part.contains("--")
                    && !part.contains("..")
            };
            if !repository
                .split_once('/')
                .is_some_and(|(owner, model)| named(owner) && named(model))
            {
                return not(
                    "hf:// is followed by an owner and a model of Hugging Face, such as hf://Qwen/Qwen3-8B",
                );
            }
            return match revision {
                Some("") => not(
                    "nothing follows the colon: write a branch, a tag or a commit there, or leave the colon out",
                ),
                Some(r) if r.contains('/') => {
                    not("a revision holds no /: name such a branch by its commit")
                }
                Some(r) if !folder(r) => {
                    not("what follows the colon is not a branch, a tag or a commit")
                }
                _ => Ok(Self {
                    text: source.to_owned(),
                }),
            };
        }
        if let Some(rest) = source.strip_prefix("s3://") {
            let (bucket, path) = rest.split_once('/').unwrap_or((rest, ""));
            if BucketName::parse(bucket).is_err() || !(path.is_empty() || folder(path)) {
                return not(
                    "s3:// is followed by a bucket and a folder in it, such as s3://acme-models/qwen3-8b",
                );
            }
        } else if let Some(rest) = source.strip_prefix(Self::VOLUME) {
            let (claim, path) = rest.split_once('/').unwrap_or((rest, ""));
            if StorageClassName::parse(claim).is_err() || !(path.is_empty() || folder(path)) {
                return not(
                    "pvc:// is followed by a volume claim and a folder in it, such as pvc://acme-models/qwen3-8b",
                );
            }
        } else {
            return not(
                "write hf://owner/model for one on Hugging Face, s3://bucket/folder or pvc://claim/folder",
            );
        }
        Ok(Self {
            text: source.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The branch, tag or commit of a model on Hugging Face, when it names
    /// one.
    pub fn revision(&self) -> Option<&str> {
        self.text
            .strip_prefix(Self::HUGGING_FACE)?
            .split_once(':')
            .map(|(_, revision)| revision)
    }

    /// Whether the files are in a volume of the team's models already, so
    /// that nothing fetches them.
    pub fn is_a_volume(&self) -> bool {
        self.text.starts_with(Self::VOLUME)
    }

    /// The claim of the volume that the files are in already, when they are.
    pub fn claim(&self) -> Option<&str> {
        let rest = self.text.strip_prefix(Self::VOLUME)?;
        rest.split('/').next()
    }

    /// Why the source does not say for good which files it means, if it does
    /// not: a model on Hugging Face without its full commit, since a branch
    /// or a tag can move. An object store and a volume have no commit to
    /// name.
    pub fn unpinned(&self) -> Option<String> {
        if !self.text.starts_with(Self::HUGGING_FACE) {
            return None;
        }
        let commit =
            |r: &str| r.len() == 40 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        match self.revision() {
            Some(r) if commit(r) => None,
            Some(r) => Some(format!(
                "names the revision {r}, which can move: write the full commit after the colon, 40 characters"
            )),
            None => Some(
                "names no revision, so its files can change: write the full commit after a colon, 40 characters"
                    .to_owned(),
            ),
        }
    }
}

text_value!(ModelSource);
string_deserialize!(ModelSource);
string_schema!(
    ModelSource,
    "^(hf://[A-Za-z0-9._-]+/[A-Za-z0-9._-]+(:[A-Za-z0-9._=+-]+)?|(s3|pvc)://[a-z0-9.-]+(/[A-Za-z0-9._=+-]+)*)/?$",
    "Where a model's files are: hf://owner/model:revision, s3://bucket/folder or pvc://claim/folder."
);

/// A value that a file may write as text or as a number, as text. `form` is
/// what the field holds, for a value that is neither.
pub(crate) fn scalar<'de, D: Deserializer<'de>>(
    d: D,
    form: &'static str,
) -> Result<String, D::Error> {
    struct Scalar(&'static str);
    impl serde::de::Visitor<'_> for Scalar {
        type Value = String;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str(self.0)
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<String, E> {
            Ok(v.to_owned())
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<String, E> {
            Ok(v.to_string())
        }
        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<String, E> {
            Ok(v.to_string())
        }
        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<String, E> {
            Ok(v.to_string())
        }
    }
    d.deserialize_any(Scalar(form))
}

/// `text` as a number of thousandths: digits, and at most three more after a
/// point.
fn thousandths(text: &str) -> Option<u64> {
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    let (whole, part) = text.split_once('.').unwrap_or((text, "0"));
    if !digits(whole) || !digits(part) || part.len() > 3 {
        return None;
    }
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1000)?
        .checked_add(format!("{part:0<3}").parse().ok()?)
}

/// How long an answer may take to begin or to go on, such as `50ms`, `1s` or
/// `1.5s`.
#[derive(Debug, Clone)]
pub struct Latency {
    text: String,
    micros: u64,
}

impl Latency {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || {
            format!(
                "{text:?} is not a time such as 50ms, 1s or 1.5s: write it in seconds, s, or thousandths of a second, ms"
            )
        };
        let micros = if let Some(millis) = text.strip_suffix("ms") {
            thousandths(millis)
        } else {
            text.strip_suffix('s')
                .and_then(thousandths)
                .and_then(|millis| millis.checked_mul(1000))
        };
        match micros {
            None => Err(not()),
            Some(0) => Err(format!(
                "{text:?} is no time at all: write one such as 50ms or 1s"
            )),
            Some(micros) => Ok(Self {
                text: text.to_owned(),
                micros,
            }),
        }
    }

    /// The time in millionths of a second.
    pub fn micros(&self) -> u64 {
        self.micros
    }
}

impl PartialEq for Latency {
    fn eq(&self, other: &Self) -> bool {
        self.micros == other.micros
    }
}

impl Eq for Latency {}

text_value!(Latency);

impl<'de> Deserialize<'de> for Latency {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = scalar(d, "a time such as 50ms, 1s or 1.5s")?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

string_schema!(
    Latency,
    "^[0-9]+(\\.[0-9]{1,3})?(ms|s)$",
    "A short time such as 50ms, 1s or 1.5s."
);

/// A share of the calls, such as `99%` or `99.5%`.
#[derive(Debug, Clone)]
pub struct Percent {
    text: String,
    hundredths: u32,
}

impl Percent {
    /// The whole.
    const ALL: u32 = 10_000;

    pub fn parse(text: &str) -> Result<Self, String> {
        let hundredths = text
            .strip_suffix('%')
            .and_then(thousandths)
            .filter(|n| n % 10 == 0)
            .and_then(|n| u32::try_from(n / 10).ok())
            .filter(|n| (1..=Self::ALL).contains(n));
        match hundredths {
            Some(hundredths) => Ok(Self {
                text: text.to_owned(),
                hundredths,
            }),
            None => Err(format!(
                "{text:?} is not a share of the calls such as 99% or 99.5%: write it with its %, more than 0% and at most 100%"
            )),
        }
    }

    /// The share in hundredths of a percent: 9950 for `99.5%`.
    pub fn hundredths(&self) -> u32 {
        self.hundredths
    }
}

impl PartialEq for Percent {
    fn eq(&self, other: &Self) -> bool {
        self.hundredths == other.hundredths
    }
}

impl Eq for Percent {}

text_value!(Percent);

impl<'de> Deserialize<'de> for Percent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = scalar(d, "a share of the calls such as 99%")?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

string_schema!(
    Percent,
    "^[0-9]{1,3}(\\.[0-9]{1,2})?%$",
    "A share of the calls, such as 99% or 99.5%."
);

/// A login on the Git host, such as `alice`, or an app's bot such as
/// `tenir[bot]`. Logins compare without regard to case, as GitHub's do.
#[derive(Debug, Clone)]
pub struct Login {
    text: String,
}

impl Login {
    pub fn parse(text: &str) -> Result<Self, String> {
        let user = text.strip_suffix("[bot]").unwrap_or(text);
        let valid = !user.is_empty()
            && user.len() <= 39
            && user.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !user.starts_with('-')
            && !user.ends_with('-')
            && !user.contains("--");
        if valid {
            Ok(Self {
                text: text.to_owned(),
            })
        } else {
            Err(format!("{text:?} is not a GitHub login"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_bot(&self) -> bool {
        self.text.ends_with("[bot]")
    }

    /// Whether `login` names the same account, ignoring case.
    pub fn matches(&self, login: &str) -> bool {
        self.text.eq_ignore_ascii_case(login)
    }

    fn key(&self) -> String {
        self.text.to_ascii_lowercase()
    }
}

impl PartialEq for Login {
    fn eq(&self, other: &Self) -> bool {
        self.matches(&other.text)
    }
}

impl Eq for Login {}

impl PartialOrd for Login {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Login {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl Hash for Login {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

text_value!(Login);
string_deserialize!(Login);
string_schema!(
    Login,
    "^[A-Za-z0-9-]{1,39}(\\[bot\\])?$",
    "A GitHub login, or an app's bot such as tenir[bot]."
);

/// Where images are pushed: a registry host with an optional port and an
/// optional path, such as `registry.example.com/acme/agents` or `localhost:5001`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegistryPath {
    text: String,
}

impl RegistryPath {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not =
            || format!("{text:?} is not a registry path such as registry.example.com/acme/agents");
        let mut parts = text.split('/');
        let host = parts.next().ok_or_else(not)?;
        let (name, port) = host.split_once(':').unwrap_or((host, ""));
        Host::parse(name).map_err(|_| not())?;
        if host.contains(':') && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit())) {
            return Err(not());
        }
        for part in parts {
            let ok = !part.is_empty()
                && part.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
                })
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part.as_bytes()[part.len() - 1].is_ascii_alphanumeric();
            if !ok {
                return Err(not());
            }
        }
        Ok(Self {
            text: text.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(RegistryPath);
string_deserialize!(RegistryPath);
string_schema!(
    RegistryPath,
    "^[a-z0-9.-]+(:[0-9]+)?(/[a-z0-9._-]+)*$",
    "A registry path such as registry.example.com/acme/agents."
);

/// A container image reference: `[registry/]repository[:tag][@sha256:<hex>]`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImageRef {
    text: String,
    name_end: usize,
    tag: Option<(usize, usize)>,
}

impl ImageRef {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = |why: &str| format!("{text:?} is not an image reference: {why}");
        let (rest, digest) = match text.split_once('@') {
            Some((rest, digest)) => (rest, Some(digest)),
            None => (text, None),
        };
        if let Some(digest) = digest {
            let hex = digest
                .strip_prefix("sha256:")
                .ok_or_else(|| not("the digest must start with sha256:"))?;
            if hex.len() != 64
                || !hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(not(
                    "the digest must be sha256: and 64 lowercase hex digits",
                ));
            }
        }
        let last_slash = rest.rfind('/').map_or(0, |i| i + 1);
        let (name, tag) = match rest[last_slash..].find(':') {
            Some(i) => (&rest[..last_slash + i], Some(&rest[last_slash + i + 1..])),
            None => (rest, None),
        };
        if let Some(tag) = tag {
            let ok = !tag.is_empty()
                && tag.len() <= 128
                && tag
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
                && !tag.starts_with(['.', '-']);
            if !ok {
                return Err(not("the tag is not valid"));
            }
        }
        let mut parts: Vec<&str> = name.split('/').collect();
        if parts.len() > 1 {
            let first = parts[0];
            if first.contains('.') || first.contains(':') || first == "localhost" {
                RegistryPath::parse(first).map_err(|_| not("the registry host is not valid"))?;
                parts.remove(0);
            }
        }
        let path_ok = parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
                })
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part.as_bytes()[part.len() - 1].is_ascii_alphanumeric()
        });
        if !path_ok {
            return Err(not(
                "the repository must be lowercase letters, digits and . _ -",
            ));
        }
        let tag = tag.map(|t| (name.len() + 1, name.len() + 1 + t.len()));
        Ok(Self {
            text: text.to_owned(),
            name_end: name.len(),
            tag,
        })
    }

    /// The registry and repository, without tag or digest.
    pub fn name(&self) -> &str {
        &self.text[..self.name_end]
    }

    pub fn tag(&self) -> Option<&str> {
        self.tag.map(|(start, end)| &self.text[start..end])
    }

    /// The digest, such as `sha256:9f2c…`, when the reference pins one.
    pub fn digest(&self) -> Option<&str> {
        self.text.split_once('@').map(|(_, digest)| digest)
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

text_value!(ImageRef);
string_deserialize!(ImageRef);
string_schema!(
    ImageRef,
    "^[a-z0-9]([a-z0-9._:/-]*[a-z0-9])?(:[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?(@sha256:[a-f0-9]{64})?$",
    "A container image, pinned by digest once accepted: registry/repository@sha256:…"
);

/// A Git repository that a workload may reach, over HTTPS and without
/// credentials in the address.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GitUrl {
    text: String,
}

impl GitUrl {
    pub fn parse(text: &str) -> Result<Self, String> {
        let rest = text
            .strip_prefix("https://")
            .ok_or_else(|| format!("{text:?} must be an https:// address"))?;
        let (authority, path) = rest
            .split_once('/')
            .ok_or_else(|| format!("{text:?} has no repository path"))?;
        if authority.contains('@') {
            return Err(format!(
                "{text:?} carries a credential; credentials are injected by the gateway and never written in the record"
            ));
        }
        let (host, port) = authority.split_once(':').unwrap_or((authority, ""));
        Host::parse(host).map_err(|e| format!("{text:?}: {e}"))?;
        if authority.contains(':') && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(format!("{text:?} has an invalid port"));
        }
        let path_ok = !path.is_empty()
            && path.split('/').all(|part| {
                !part.is_empty()
                    && part != "."
                    && part != ".."
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            });
        if !path_ok {
            return Err(format!("{text:?} has an invalid repository path"));
        }
        Ok(Self {
            text: text.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The host name, without the port.
    pub fn host(&self) -> &str {
        let rest = &self.text["https://".len()..];
        let authority = rest.split('/').next().unwrap_or(rest);
        authority.split(':').next().unwrap_or(authority)
    }
}

text_value!(GitUrl);
string_deserialize!(GitUrl);
string_schema!(
    GitUrl,
    "^https://[^@/]+/.+$",
    "An https:// Git address with no credentials in it."
);

/// A moment in time, written in RFC 3339, such as `2026-11-20T07:00:03Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(jiff::Timestamp);

impl Timestamp {
    pub fn parse(text: &str) -> Result<Self, String> {
        text.parse::<jiff::Timestamp>().map(Self).map_err(|e| {
            format!("{text:?} is not an RFC 3339 time such as 2026-11-20T07:00:03Z: {e}")
        })
    }

    pub fn now() -> Self {
        Self(jiff::Timestamp::now())
    }

    pub fn from_jiff(t: jiff::Timestamp) -> Self {
        Self(t)
    }

    pub fn as_jiff(&self) -> jiff::Timestamp {
        self.0
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&self.0)
    }
}

string_deserialize!(Timestamp);
string_schema!(
    Timestamp,
    "^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\\.[0-9]+)?(Z|[+-][0-9]{2}:[0-9]{2})$",
    "An RFC 3339 time such as 2026-11-20T07:00:03Z."
);

/// A workload by team and name: `growth/release-notes`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkloadRef {
    pub team: crate::Name,
    pub name: crate::Name,
}

impl WorkloadRef {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || format!("{text:?} is not a workload such as growth/release-notes");
        let (team, name) = text.split_once('/').ok_or_else(not)?;
        Ok(Self {
            team: crate::Name::new(team).map_err(|e| e.to_string())?,
            name: crate::Name::new(name).map_err(|e| e.to_string())?,
        })
    }
}

impl fmt::Display for WorkloadRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.team, self.name)
    }
}

impl Serialize for WorkloadRef {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

string_deserialize!(WorkloadRef);
string_schema!(
    WorkloadRef,
    "^[a-z0-9]([-a-z0-9]*[a-z0-9])?/[a-z0-9]([-a-z0-9]*[a-z0-9])?$",
    "A workload by team and name, such as growth/release-notes."
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_in_seconds_or_thousandths_and_a_share_has_its_percent_sign() {
        for (text, micros) in [
            ("50ms", 50_000),
            ("7.5ms", 7_500),
            ("1s", 1_000_000),
            ("1.5s", 1_500_000),
            ("90s", 90_000_000),
        ] {
            let time = Latency::parse(text).unwrap();
            assert_eq!((time.micros(), time.to_string().as_str()), (micros, text));
        }
        assert_eq!(Latency::parse("1s"), Latency::parse("1000ms"));
        for bad in [
            "", "s", "1", "1m", "0s", "0.0ms", "1.2345s", "-1s", "1 s", "1.s", ".5s",
        ] {
            assert!(Latency::parse(bad).is_err(), "{bad}");
        }
        for (text, hundredths) in [
            ("99%", 9_900),
            ("99.5%", 9_950),
            ("99.99%", 9_999),
            ("100%", 10_000),
        ] {
            let share = Percent::parse(text).unwrap();
            assert_eq!(
                (share.hundredths(), share.to_string().as_str()),
                (hundredths, text)
            );
        }
        for bad in [
            "", "%", "99", "0.99", "0%", "101%", "99.999%", "99 %", "-1%",
        ] {
            assert!(Percent::parse(bad).is_err(), "{bad}");
        }
    }

    /// The script that starts a model's server reads the source as shell
    /// text, so no source holds a character that a shell acts on.
    #[test]
    fn no_source_holds_a_character_that_a_shell_acts_on() {
        for shell in [
            ' ', '\t', '\n', '$', '`', '"', '\'', '\\', ';', '&', '|', '<', '>', '(', ')', '{',
            '}', '[', ']', '*', '?', '!', '#', '~', '^', '%', ',', '@',
        ] {
            for source in [
                format!("hf://Qwen/Qwen3{shell}8B"),
                format!("hf://Qwen/Qwen3-8B:v1{shell}x"),
                format!("s3://acme/qwen{shell}x"),
                format!("pvc://acme/qwen{shell}x"),
                format!("pvc://ac{shell}me/qwen"),
            ] {
                assert!(ModelSource::parse(&source).is_err(), "{source:?}");
            }
        }
        for plus in [
            "hf://Qwen/Qwen3-8B:v1+cu130",
            "s3://acme/qwen+awq",
            "pvc://acme/qwen+awq",
        ] {
            assert!(ModelSource::parse(plus).is_ok(), "{plus}");
        }
    }

    #[test]
    fn a_model_s_source_names_an_owner_and_a_model_a_bucket_or_a_claim() {
        let commit = "9c925d64d72725edaf899c6cb9c377fd0709d9c5";
        for good in [
            "hf://Qwen/Qwen3-8B",
            "hf://Qwen/Qwen3-8B:main",
            "hf://meta-llama/Llama-3.1-8B-Instruct:v1.0",
            "s3://acme-models",
            "s3://acme-models/qwen3-8b/v2",
            "pvc://acme-models",
            "pvc://acme-models/Qwen3-8B",
        ] {
            assert_eq!(ModelSource::parse(good).unwrap().as_str(), good);
        }
        for (bad, why) in [
            ("Qwen/Qwen3-8B", "write hf://owner/model"),
            (
                "https://huggingface.co/Qwen/Qwen3-8B",
                "write hf://owner/model",
            ),
            ("hf://Qwen", "an owner and a model"),
            (
                "hf://Qwen/Qwen3-8B/model.safetensors",
                "an owner and a model",
            ),
            ("hf://Qwen/Qwen3 8B", "an owner and a model"),
            ("hf://Qwen/Qwen3-8B:", "nothing follows the colon"),
            (
                "hf://Qwen/Qwen3-8B:refs/pr/1",
                "name such a branch by its commit",
            ),
            ("hf://Qwen/Qwen3-8B:a:b", "not a branch, a tag or a commit"),
            ("s3://Acme/model", "a bucket and a folder"),
            ("s3://acme-models/../other", "a bucket and a folder"),
            ("s3://acme-models//model", "a bucket and a folder"),
            ("pvc://Acme_models/model", "a volume claim and a folder"),
        ] {
            let said = ModelSource::parse(bad).unwrap_err();
            assert!(said.contains(why), "{bad}: {said}");
        }
        let pinned = |text: &str| ModelSource::parse(text).unwrap().unpinned();
        assert_eq!(pinned(&format!("hf://Qwen/Qwen3-8B:{commit}")), None);
        assert_eq!(pinned("s3://acme-models/qwen3-8b"), None);
        assert_eq!(pinned("pvc://acme-models"), None);
        for moves in ["hf://Qwen/Qwen3-8B", "hf://Qwen/Qwen3-8B:9c925d6"] {
            assert!(pinned(moves).unwrap().contains("full commit"), "{moves}");
        }
    }

    #[test]
    fn a_prometheus_answers_at_a_host_and_may_be_under_a_path() {
        for good in [
            "http://prometheus.monitoring.svc:9090",
            "https://prometheus.example.com",
            "https://metrics.example.com/prometheus",
            "http://10.0.0.7:9090",
        ] {
            assert_eq!(PrometheusAddress::parse(good).unwrap().as_str(), good);
        }
        assert_eq!(
            PrometheusAddress::parse("http://prometheus:9090/")
                .unwrap()
                .as_str(),
            "http://prometheus:9090"
        );
        for bad in [
            "",
            "prometheus:9090",
            "ftp://prometheus",
            "http://",
            "http://Prometheus:9090",
            "http://prometheus:0",
            "http://prometheus:9090//api",
            "http://prometheus:9090/?a=b",
            "http://a:b@prometheus:9090",
        ] {
            assert!(PrometheusAddress::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_node_s_label_has_a_name_and_a_value() {
        for key in ["pool", "cloud.google.com/gke-accelerator", "a_b.c-d"] {
            assert!(is_label_key(key), "{key}");
        }
        for key in ["", "/pool", "a/b/c", "gpu type", "-pool", "example.com/"] {
            assert!(!is_label_key(key), "{key}");
        }
        for value in ["", "true", "NVIDIA-H100", "a.b_c"] {
            assert!(is_label_value(value), "{value}");
        }
        for value in ["large models", "-x", "x-"] {
            assert!(!is_label_value(value), "{value}");
        }
    }

    #[test]
    fn timestamps_and_workload_references() {
        let t = Timestamp::parse("2026-11-20T07:00:03Z").unwrap();
        assert_eq!(t.to_string(), "2026-11-20T07:00:03Z");
        assert!(Timestamp::parse("2026-11-20T08:00:03+01:00").unwrap() == t);
        for bad in ["2026-11-20", "2026-11-20T07:00:03", "yesterday"] {
            assert!(Timestamp::parse(bad).is_err(), "{bad}");
        }
        let w = WorkloadRef::parse("growth/release-notes").unwrap();
        assert_eq!(
            (w.team.as_str(), w.name.as_str()),
            ("growth", "release-notes")
        );
        for bad in ["growth", "growth/", "Growth/x", "a/b/c"] {
            assert!(WorkloadRef::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn image_references_split_into_name_tag_and_digest() {
        let hex = "9f2c".repeat(16);
        let pinned = ImageRef::parse(&format!("ghcr.io/acme/agent@sha256:{hex}")).unwrap();
        assert_eq!(pinned.name(), "ghcr.io/acme/agent");
        assert_eq!(pinned.tag(), None);
        assert_eq!(pinned.digest(), Some(format!("sha256:{hex}").as_str()));
        let both = ImageRef::parse(&format!("localhost:5001/echo:1.2@sha256:{hex}")).unwrap();
        assert_eq!(
            (both.name(), both.tag()),
            ("localhost:5001/echo", Some("1.2"))
        );
        let short = ImageRef::parse("python:3.12-slim").unwrap();
        assert_eq!(
            (short.name(), short.tag(), short.digest()),
            ("python", Some("3.12-slim"), None)
        );
        for bad in [
            "",
            "GHCR.io/Acme/agent",
            "ghcr.io/acme/Agent:1",
            "ghcr.io/acme/agent@sha256:abc",
            "ghcr.io/acme/agent@md5:0123",
            "ghcr.io/acme/agent:",
            "ghcr.io//agent",
            "ghcr.io/acme/agent:-x",
        ] {
            assert!(ImageRef::parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn git_urls_are_https_without_credentials() {
        assert!(GitUrl::parse("https://github.com/acme/app.git").is_ok());
        assert!(GitUrl::parse("https://git.example.com:8443/team/app").is_ok());
        for bad in [
            "git@github.com:acme/app.git",
            "http://github.com/acme/app.git",
            "https://user:token@github.com/acme/app.git",
            "https://github.com",
            "https://github.com/acme/../app",
            "https://github.com/acme/app?ref=x",
        ] {
            assert!(GitUrl::parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn quantities_parse_to_thousandths() {
        for (text, millis) in [
            ("4", 4_000),
            ("500m", 500),
            ("0.5", 500),
            (".5", 500),
            ("1.5", 1_500),
            ("2k", 2_000_000),
            ("8Gi", 8 * (1u128 << 30) * 1000),
            ("512Mi", 512 * (1u128 << 20) * 1000),
            ("1G", 1_000_000_000_000),
            ("0", 0),
        ] {
            assert_eq!(Quantity::parse(text).unwrap().millis(), millis, "{text}");
        }
        for bad in [
            "", "8GB", "1.2.3", "-1", "+1", "4 ", "0.0001", "Gi", ".", "1e3",
        ] {
            assert!(Quantity::parse(bad).is_err(), "{bad:?} should not parse");
        }
        assert_eq!(
            Quantity::parse("1").unwrap(),
            Quantity::parse("1000m").unwrap()
        );
    }

    #[test]
    fn durations_parse_to_seconds() {
        for (text, seconds) in [
            ("90s", 90),
            ("10m", 600),
            ("72h", 259_200),
            ("3d", 259_200),
            ("1h30m", 5_400),
        ] {
            assert_eq!(Duration::parse(text).unwrap().seconds(), seconds, "{text}");
        }
        for bad in ["", "10", "m", "10x", "1.5h", "-1h", "10 m"] {
            assert!(Duration::parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn dates_check_the_calendar() {
        for ok in ["2027-01-31", "2028-02-29", "2026-11-16"] {
            assert!(Date::parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "2027-02-29",
            "2027-13-01",
            "2027-00-10",
            "2027-1-1",
            "27-01-01",
            "2027/01/01",
        ] {
            assert!(Date::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hosts_logins_and_registries() {
        assert!(Host::parse("api.github.com").is_ok());
        for bad in [
            "https://github.com",
            "GitHub.com",
            "github.com:443",
            "-a.com",
            "a..com",
            "",
        ] {
            assert!(Host::parse(bad).is_err(), "{bad}");
        }
        assert!(Login::parse("Avery").unwrap().matches("avery"));
        assert!(Login::parse("tenir[bot]").unwrap().is_bot());
        for bad in [
            "",
            "-alice",
            "al--ice",
            "alice-",
            "al ice",
            "a".repeat(40).as_str(),
        ] {
            assert!(Login::parse(bad).is_err(), "{bad}");
        }
        for ok in [
            "ghcr.io/acme/agents",
            "localhost:5001",
            "kind-registry:5000/tenir",
            "ghcr.io",
        ] {
            assert!(RegistryPath::parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "https://ghcr.io/x",
            "ghcr.io/Acme",
            "ghcr.io//x",
            "host:/x",
            "ghcr.io/x/",
        ] {
            assert!(RegistryPath::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_console_is_https_or_this_machine_s_own_address() {
        for ok in [
            "https://tenir.example.com",
            "https://tenir.example.com/",
            "https://tenir.example.com:8443",
            "http://127.0.0.1:8070",
            "http://localhost:8070",
            "http://[::1]:8070",
            "http://localhost",
        ] {
            let address = ConsoleAddress::parse(ok).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(address.as_str(), ok);
            assert!(!address.origin().ends_with('/'));
        }
        let address = ConsoleAddress::parse("https://tenir.example.com/").unwrap();
        assert_eq!(
            address.callback(),
            "https://tenir.example.com/github/callback"
        );
        assert!(address.is_secure());
        assert!(
            !ConsoleAddress::parse("http://127.0.0.1:8070")
                .unwrap()
                .is_secure()
        );
        for bad in [
            "tenir.example.com",
            "http://tenir.example.com",
            "http://10.0.0.5:8070",
            "https://Tenir.example.com",
            "https://tools.example.com/tenir",
            "https://tenir.example.com?x=1",
            "https://tenir.example.com#top",
            "https://someone@tenir.example.com",
            "https://tenir.example.com:0",
            "https://tenir.example.com:65536",
            "https://tenir.example.com:",
            "https://-tenir.example.com",
            "https://tenir..example.com",
            "javascript:alert(1)",
            "ftp://tenir.example.com",
        ] {
            assert!(ConsoleAddress::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn snapshot_storage_values() {
        for ok in [
            "https://fsn1.your-objectstorage.com",
            "https://s3.us-east-1.amazonaws.com/",
            "http://minio.storage.svc:9000",
            "http://10.0.0.7:9000",
        ] {
            let endpoint = StorageEndpoint::parse(ok).unwrap_or_else(|e| panic!("{e}"));
            assert!(!endpoint.as_str().ends_with('/'));
        }
        for bad in [
            "s3.amazonaws.com",
            "ftp://store.example.com",
            "https://store.example.com/bucket",
            "https://key:secret@store.example.com",
            "https://Store.example.com",
            "https://store.example.com:0",
        ] {
            assert!(StorageEndpoint::parse(bad).is_err(), "{bad}");
        }
        for ok in ["ate", "acme-ate-snapshots", "acme.snapshots.1"] {
            assert!(BucketName::parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "ab",
            "Acme",
            "-acme",
            "acme-",
            "acme..x",
            "acme_x",
            &"a".repeat(64),
        ] {
            assert!(BucketName::parse(bad).is_err(), "{bad}");
        }
        for ok in ["us-east-1", "fsn1", "auto"] {
            assert!(StorageRegion::parse(ok).is_ok(), "{ok}");
        }
        for bad in ["", "US-EAST-1", "eu west"] {
            assert!(StorageRegion::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn node_paths() {
        for ok in ["/etc/kubernetes/cri_auth_config.yaml", "/opt/bin", "/a"] {
            assert_eq!(NodePath::parse(ok).unwrap().as_str(), ok);
        }
        assert_eq!(NodePath::parse("/opt/bin/").unwrap().as_str(), "/opt/bin");
        for bad in [
            "",
            "/",
            "opt/bin",
            "~/bin",
            "//opt",
            "/opt//bin",
            "/opt/../etc",
            "/opt/./bin",
            "/opt/b in",
            "/opt/bin\n",
            "/opt/{{x}}",
        ] {
            assert!(NodePath::parse(bad).is_err(), "{bad:?}");
        }
    }
}
