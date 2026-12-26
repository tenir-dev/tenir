// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What calls a model and what its team promises them: the classes of its
//! traffic, in the order of their priority.
//!
//! ```yaml
//! traffic:                       # the first class matters most
//!   chat:
//!     shape: { prompt: 2300, sharedPrefix: 2000, output: 250, turns: 8, gap: 60s }
//!     slo: { ttft: 1s, tpot: 50ms, goodput: 99% }
//!   documents:
//!     shape: { prompt: 30000-100000, output: 300 }
//!     slo: { ttft: 5s, tpot: 80ms, goodput: 95% }
//!   batch:
//!     shape: { prompt: 1500, sharedPrefix: 400, output: 120 }
//!     sheddable: true            # served when there is room, refused first
//! ```

use std::borrow::Cow;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{Error as _, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::model;
use crate::name::Name;
use crate::parse::Errors;
use crate::values::{Duration, Latency, Percent, scalar};

/// The most characters in the name of a class. What the cluster holds for a
/// class of a version is named `<model>-<id>-<class>`, and a Job that proves
/// it has the number of its try after that, one digit, inside Kubernetes's 63.
pub const CLASS_NAME_MAX: usize = Name::MAX - model::NAME_MAX - model::ID_LEN - 4;

/// The step of a model's proof in the changelog that says how all its classes
/// did together. The steps of the classes have their names, and no class can
/// have this one: it is longer than [`CLASS_NAME_MAX`].
pub const CLASSES_TOGETHER: &str = "all-classes-at-the-same-time";

/// The most classes with an SLO. Tenir gives them the priorities 100, 90 and
/// so on down to 10, since 0 is a call's that names no class.
pub const SLO_CLASSES_MAX: usize = 10;

/// What a model without a class is told.
pub(crate) const NO_CLASS: &str = "must have at least one class of calls, such as chat: { shape: { prompt: 2000, output: 300 }, slo: { ttft: 1s, tpot: 50ms, goodput: 99% } }";

/// The classes of a model's traffic, in the order that the file lists them,
/// which is the order of their priority.
///
/// The order is kept by [`crate::from_yaml`]. A map of JSON forgets it, so a
/// file that goes through one comes back in the order of the names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Traffic(Vec<(Name, TrafficClass)>);

impl Traffic {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// The classes, the one that matters most first.
    pub fn iter(&self) -> impl Iterator<Item = (&Name, &TrafficClass)> {
        self.0.iter().map(|(name, class)| (name, class))
    }

    /// The names of the classes, the one that matters most first.
    pub fn names(&self) -> impl Iterator<Item = &Name> {
        self.0.iter().map(|(name, _)| name)
    }

    pub fn get(&self, name: &str) -> Option<&TrafficClass> {
        self.iter()
            .find(|(class, _)| class.as_str() == name)
            .map(|(_, class)| class)
    }

    /// Puts the classes in the order of `names`.
    pub(crate) fn in_order(&mut self, names: &[String]) {
        self.0.sort_by_key(|(name, _)| {
            names
                .iter()
                .position(|n| n == name.as_str())
                .unwrap_or(names.len())
        });
    }

    /// What is wrong with the classes, each under `traffic`.
    pub(crate) fn validate(&self, errors: &mut Errors) {
        check_classes(
            errors,
            "traffic",
            self.iter().map(|(name, class)| (name, &class.promise)),
            |_, name| format!("traffic.{name}"),
        );
        for (name, class) in self.iter() {
            class
                .shape
                .validate(errors, &format!("traffic.{name}.shape"));
        }
    }
}

/// What is wrong with a model's classes as a list: how many there are, what
/// they are called and what they promise. The workload file and the platform
/// file both hold them. `at` is the field of one class.
pub(crate) fn check_classes<'a>(
    errors: &mut Errors,
    field: &str,
    classes: impl Iterator<Item = (&'a Name, &'a Promise)>,
    at: impl Fn(usize, &Name) -> String,
) {
    let classes: Vec<_> = classes.collect();
    let kept = classes
        .iter()
        .filter(|(_, promise)| promise.slo().is_some())
        .count();
    if classes.is_empty() {
        errors.push(field, NO_CLASS);
    } else if kept == 0 {
        errors.push(
            field,
            "every class is sheddable, so there is nothing to keep: give at least one class an slo",
        );
    } else if kept > SLO_CLASSES_MAX {
        errors.push(
            field,
            format!("{kept} classes have an slo: at most {SLO_CLASSES_MAX} can, so put together the ones that promise the same"),
        );
    }
    for (i, (name, _)) in classes.iter().enumerate() {
        let length = name.as_str().len();
        if length > CLASS_NAME_MAX {
            errors.push(
                at(i, name),
                format!("the name is {length} characters: the name of a class has at most {CLASS_NAME_MAX}"),
            );
        }
        if classes[..i].iter().any(|(other, _)| other == name) {
            errors.push(at(i, name), format!("{name} appears more than once"));
        }
    }
}

impl Serialize for Traffic {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (name, class) in &self.0 {
            map.serialize_entry(name, class)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Traffic {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Classes;
        impl<'de> Visitor<'de> for Classes {
            type Value = Traffic;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("the classes of calls by their names, such as chat: { shape: { prompt: 2000, output: 300 }, sheddable: true }")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Traffic, A::Error> {
                let mut classes = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    classes.push(entry);
                }
                Ok(Traffic(classes))
            }
        }
        d.deserialize_map(Classes)
    }
}

impl JsonSchema for Traffic {
    fn schema_name() -> Cow<'static, str> {
        "Traffic".into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "propertyNames": generator.subschema_for::<Name>(),
            "additionalProperties": generator.subschema_for::<TrafficClass>(),
        })
    }
}

/// One class of calls: what they look like, and what they are promised.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TrafficClassFile", into = "TrafficClassFile")]
pub struct TrafficClass {
    pub shape: Shape,
    pub promise: Promise,
}

/// What a class is promised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Promise {
    /// This much, and the model is kept only while it holds.
    Slo(Slo),
    /// Nothing: its calls are answered when there is room, and refused first
    /// when there is none.
    Sheddable,
}

impl Promise {
    pub fn slo(&self) -> Option<&Slo> {
        match self {
            Promise::Slo(slo) => Some(slo),
            Promise::Sheddable => None,
        }
    }

    /// The promise as `slo` and `sheddable` write it, exactly one of them.
    pub(crate) fn read(slo: Option<Slo>, sheddable: bool) -> Result<Self, &'static str> {
        match (slo, sheddable) {
            (Some(slo), false) => Ok(Promise::Slo(slo)),
            (None, true) => Ok(Promise::Sheddable),
            (Some(_), true) => Err(
                "a class with an slo is not sheddable: keep slo to promise it, or sheddable: true to refuse its calls first",
            ),
            (None, false) => Err(
                "a class says what its calls are promised: write slo: { ttft: 1s, tpot: 50ms, goodput: 99% }, or sheddable: true to serve them only when there is room",
            ),
        }
    }

    pub(crate) fn write(self) -> (Option<Slo>, bool) {
        match self {
            Promise::Slo(slo) => (Some(slo), false),
            Promise::Sheddable => (None, true),
        }
    }
}

/// One class of calls to a model. It has `shape`, and either `slo` or
/// `sheddable: true`.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(
    deny_unknown_fields,
    rename_all = "camelCase",
    expecting = "a class of calls, such as { shape: { prompt: 2000, output: 300 }, sheddable: true }"
)]
struct TrafficClassFile {
    /// What a call of the class looks like, roughly. Tenir measures the
    /// model with calls of this shape.
    #[schemars(with = "Shape")]
    shape: Option<Shape>,
    /// What the calls are promised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slo: Option<Slo>,
    /// Promises nothing: the calls are answered when there is room, and
    /// refused first when there is none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    sheddable: bool,
}

impl TryFrom<TrafficClassFile> for TrafficClass {
    type Error = &'static str;
    fn try_from(file: TrafficClassFile) -> Result<Self, Self::Error> {
        Ok(Self {
            shape: file.shape.ok_or(
                "a class says what its calls look like: write shape: { prompt: 2000, output: 300 }, in tokens",
            )?,
            promise: Promise::read(file.slo, file.sheddable)?,
        })
    }
}

impl From<TrafficClass> for TrafficClassFile {
    fn from(class: TrafficClass) -> Self {
        let (slo, sheddable) = class.promise.write();
        Self {
            shape: Some(class.shape),
            slo,
            sheddable,
        }
    }
}

impl JsonSchema for TrafficClass {
    fn schema_name() -> Cow<'static, str> {
        "TrafficClass".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        TrafficClassFile::json_schema(generator)
    }
}

/// What a call of a class looks like, in tokens. A token is about four
/// characters of English.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ShapeFile", into = "ShapeFile")]
pub struct Shape {
    pub prompt: Tokens,
    pub shared_prefix: Option<u32>,
    pub output: u32,
    pub conversation: Option<Conversation>,
}

/// A class whose calls come in conversations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    /// How many calls one conversation makes, each with what was said before.
    pub turns: u32,
    /// How long passes between an answer and the next call.
    pub gap: Duration,
}

/// What a call of a class looks like, in tokens. A token is about four
/// characters of English.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(
    deny_unknown_fields,
    rename_all = "camelCase",
    expecting = "what a call looks like, in tokens, such as { prompt: 2000, output: 300 }"
)]
struct ShapeFile {
    /// How long the prompt is: a number, or a range such as `30000-100000`.
    #[schemars(with = "Tokens")]
    prompt: Option<Tokens>,
    /// How much of the prompt's start every call of the class shares, such
    /// as the instructions. Left out when they share none.
    #[serde(
        default,
        deserialize_with = "tokens",
        skip_serializing_if = "Option::is_none"
    )]
    shared_prefix: Option<u32>,
    /// How long the answer is.
    #[serde(
        default,
        deserialize_with = "tokens",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "u32")]
    output: Option<u32>,
    /// For a conversation: how many calls it makes, each with what was said
    /// before.
    #[serde(
        default,
        deserialize_with = "turns",
        skip_serializing_if = "Option::is_none"
    )]
    turns: Option<u32>,
    /// For a conversation: how long passes between an answer and the next
    /// call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gap: Option<Duration>,
}

fn tokens<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    count(d, "a number of tokens such as 300")
}

fn turns<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    count(d, "a number of turns such as 8")
}

fn count<'de, D: Deserializer<'de>>(d: D, what: &'static str) -> Result<Option<u32>, D::Error> {
    let text = scalar(d, what)?;
    whole(&text)
        .map(Some)
        .ok_or_else(|| D::Error::custom(format!("{text:?} is not {what}")))
}

/// A whole number, written the one way that it is written back: with no sign
/// and no leading zero.
fn whole(digits: &str) -> Option<u32> {
    digits
        .parse::<u32>()
        .ok()
        .filter(|n| n.to_string() == digits)
}

impl TryFrom<ShapeFile> for Shape {
    type Error = &'static str;
    fn try_from(file: ShapeFile) -> Result<Self, Self::Error> {
        let (prompt, output) = match (file.prompt, file.output) {
            (Some(prompt), Some(output)) => (prompt, output),
            (Some(_), None) => {
                return Err(
                    "it lacks output, how long an answer is in tokens: write output: 300, or your own number",
                );
            }
            (None, _) => {
                return Err(
                    "it lacks prompt, how long a prompt is in tokens: write prompt: 2000, or a range such as 500-4000",
                );
            }
        };
        let conversation = match (file.turns, file.gap) {
            (Some(turns), Some(gap)) => Some(Conversation { turns, gap }),
            (None, None) => None,
            (Some(_), None) => {
                return Err(
                    "a conversation says how long passes between its turns: write gap: 60s next to turns, or remove turns when each call stands alone",
                );
            }
            (None, Some(_)) => {
                return Err(
                    "only a conversation has a gap: write turns: 8 next to gap, or remove gap when each call stands alone",
                );
            }
        };
        Ok(Self {
            prompt,
            shared_prefix: file.shared_prefix,
            output,
            conversation,
        })
    }
}

impl From<Shape> for ShapeFile {
    fn from(shape: Shape) -> Self {
        let (turns, gap) = shape.conversation.map(|c| (c.turns, c.gap)).unzip();
        Self {
            prompt: Some(shape.prompt),
            shared_prefix: shape.shared_prefix,
            output: Some(shape.output),
            turns,
            gap,
        }
    }
}

impl JsonSchema for Shape {
    fn schema_name() -> Cow<'static, str> {
        "Shape".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = ShapeFile::json_schema(generator);
        // Read as optional only to say in its own words that it lacks one.
        schema.insert("required".into(), serde_json::json!(["prompt", "output"]));
        schema
    }
}

impl Shape {
    /// The tokens of the longest call, its prompt and its answer together.
    /// Whoever chooses how long a call a model reads asks this.
    ///
    /// The last call of a conversation carries what was said before: the
    /// first prompt, every answer, and what each later prompt added. The file
    /// says how much a prompt adds only with `sharedPrefix`, as what the
    /// longest prompt has beyond it. So for a conversation this is the least
    /// that it takes, and a longer one is possible.
    pub fn longest_call(&self) -> u128 {
        let prompt = u128::from(self.prompt.longest());
        let turns = self
            .conversation
            .as_ref()
            .map_or(1, |c| u128::from(c.turns));
        let added = self
            .shared_prefix
            .map_or(0, |shared| prompt.saturating_sub(u128::from(shared)));
        prompt + turns * u128::from(self.output) + turns.saturating_sub(1) * added
    }

    fn validate(&self, errors: &mut Errors, field: &str) {
        if self.prompt.shortest() == 0 {
            errors.push(format!("{field}.prompt"), "must be at least 1 token");
        }
        if self.output == 0 {
            errors.push(format!("{field}.output"), "must be at least 1 token");
        }
        let shortest = self.prompt.shortest();
        match self.shared_prefix {
            Some(0) => errors.push(
                format!("{field}.sharedPrefix"),
                "must be at least 1 token: leave it out when the calls share no start",
            ),
            Some(shared) if shared >= shortest && shortest > 0 => errors.push(
                format!("{field}.sharedPrefix"),
                format!("is {shared}, and the shortest prompt is {shortest}: the shared start is a part of the prompt, so it is shorter"),
            ),
            _ => {}
        }
        if let Some(conversation) = &self.conversation {
            if conversation.turns < 2 {
                errors.push(
                    format!("{field}.turns"),
                    "must be at least 2: remove turns and gap when each call stands alone",
                );
            }
            if conversation.gap.seconds() == 0 {
                errors.push(format!("{field}.gap"), "must be longer than zero");
            }
        }
    }
}

/// How many tokens: a number, or a range such as `30000-100000`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tokens {
    Exactly(u32),
    /// From the first to the second, both included.
    Between(u32, u32),
}

impl Tokens {
    pub fn parse(text: &str) -> Result<Self, String> {
        let not = || {
            format!(
                "{text:?} is not a number of tokens such as 2000, or a range such as 30000-100000"
            )
        };
        let number = |digits: &str| whole(digits).ok_or_else(not);
        let Some((from, to)) = text.split_once('-') else {
            return number(text).map(Tokens::Exactly);
        };
        let (from, to) = (number(from)?, number(to)?);
        if from >= to {
            return Err(format!(
                "{text:?} goes from {from} to {to}: a range goes from the shortest to the longest, and one length is one number"
            ));
        }
        Ok(Tokens::Between(from, to))
    }

    pub fn shortest(self) -> u32 {
        match self {
            Tokens::Exactly(n) | Tokens::Between(n, _) => n,
        }
    }

    pub fn longest(self) -> u32 {
        match self {
            Tokens::Exactly(n) | Tokens::Between(_, n) => n,
        }
    }
}

impl fmt::Display for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Tokens::Exactly(n) => write!(f, "{n}"),
            Tokens::Between(from, to) => write!(f, "{from}-{to}"),
        }
    }
}

impl Serialize for Tokens {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Tokens::Exactly(n) => s.serialize_u32(*n),
            Tokens::Between(..) => s.collect_str(self),
        }
    }
}

impl<'de> Deserialize<'de> for Tokens {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = scalar(
            d,
            "a number of tokens such as 2000, or a range such as 30000-100000",
        )?;
        Self::parse(&text).map_err(D::Error::custom)
    }
}

impl JsonSchema for Tokens {
    fn schema_name() -> Cow<'static, str> {
        "Tokens".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "How many tokens: a number, or a range such as 30000-100000.",
            "anyOf": [
                { "type": "integer", "minimum": 1 },
                { "type": "string", "pattern": "^[1-9][0-9]*(-[1-9][0-9]*)?$" }
            ]
        })
    }
}

/// What the calls of a class are promised.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SloFile", into = "SloFile")]
pub struct Slo {
    pub ttft: Latency,
    pub tpot: Latency,
    pub goodput: Percent,
}

impl Slo {
    /// The looser of the two in each of the three: who misses it misses both.
    pub fn looser(&self, other: &Self) -> Self {
        let longer = |a: &Latency, b: &Latency| if b.micros() > a.micros() { b } else { a }.clone();
        let (a, b) = (&self.goodput, &other.goodput);
        Self {
            ttft: longer(&self.ttft, &other.ttft),
            tpot: longer(&self.tpot, &other.tpot),
            goodput: if b.hundredths() < a.hundredths() {
                b
            } else {
                a
            }
            .clone(),
        }
    }
}

/// What the calls of a class are promised. It has all three.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(
    deny_unknown_fields,
    expecting = "what the calls are promised, such as { ttft: 1s, tpot: 50ms, goodput: 99% }"
)]
struct SloFile {
    /// The longest time to the first token of the answer.
    #[schemars(with = "Latency")]
    ttft: Option<Latency>,
    /// The longest time for each token after the first.
    #[schemars(with = "Latency")]
    tpot: Option<Latency>,
    /// The share of the calls that must meet both.
    #[schemars(with = "Percent")]
    goodput: Option<Percent>,
}

impl TryFrom<SloFile> for Slo {
    type Error = &'static str;
    fn try_from(file: SloFile) -> Result<Self, Self::Error> {
        Ok(Self {
            ttft: file.ttft.ok_or(
                "it lacks ttft, the longest time to the first token of an answer: write ttft: 1s, or your own time",
            )?,
            tpot: file.tpot.ok_or(
                "it lacks tpot, the longest time for each token after the first: write tpot: 50ms, or your own time",
            )?,
            goodput: file.goodput.ok_or(
                "it lacks goodput, the share of the calls that must meet both times: write goodput: 99%, or your own share",
            )?,
        })
    }
}

impl From<Slo> for SloFile {
    fn from(slo: Slo) -> Self {
        Self {
            ttft: Some(slo.ttft),
            tpot: Some(slo.tpot),
            goodput: Some(slo.goodput),
        }
    }
}

impl JsonSchema for Slo {
    fn schema_name() -> Cow<'static, str> {
        "Slo".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        SloFile::json_schema(generator)
    }
}

/// A class of a placed model: its name and what it is promised. Its shape
/// stays in the workload's file, since nothing that serves the model holds
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PlacedClassFile", into = "PlacedClassFile")]
pub struct PlacedClass {
    pub name: Name,
    pub promise: Promise,
}

/// A class of a placed model, with either `slo` or `sheddable: true`.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PlacedClassFile {
    /// The name that a call gives in its `Tenir-Class` header.
    name: Name,
    /// What the calls are promised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slo: Option<Slo>,
    /// Promises nothing: the calls are refused first when there is no room.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    sheddable: bool,
}

impl TryFrom<PlacedClassFile> for PlacedClass {
    type Error = &'static str;
    fn try_from(file: PlacedClassFile) -> Result<Self, Self::Error> {
        Ok(Self {
            name: file.name,
            promise: Promise::read(file.slo, file.sheddable)?,
        })
    }
}

impl From<PlacedClass> for PlacedClassFile {
    fn from(class: PlacedClass) -> Self {
        let (slo, sheddable) = class.promise.write();
        Self {
            name: class.name,
            slo,
            sheddable,
        }
    }
}

impl JsonSchema for PlacedClass {
    fn schema_name() -> Cow<'static, str> {
        "PlacedClass".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        PlacedClassFile::json_schema(generator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_misses_the_looser_of_two_promises_misses_both() {
        let slo = |ttft, tpot, goodput| Slo {
            ttft: Latency::parse(ttft).unwrap(),
            tpot: Latency::parse(tpot).unwrap(),
            goodput: Percent::parse(goodput).unwrap(),
        };
        let (a, b) = (slo("1s", "50ms", "99%"), slo("900ms", "60ms", "95%"));
        assert_eq!(a.looser(&b), slo("1s", "60ms", "95%"));
        assert_eq!(b.looser(&a), a.looser(&b));
        assert_eq!(a.looser(&a), a);
    }

    #[test]
    fn a_length_is_a_number_or_a_range_and_keeps_its_form() {
        for text in ["2300", "30000-100000", "1-2"] {
            assert_eq!(Tokens::parse(text).unwrap().to_string(), text);
        }
        let range = Tokens::parse("30000-100000").unwrap();
        assert_eq!((range.shortest(), range.longest()), (30_000, 100_000));
        assert_eq!(serde_json::to_value(Tokens::Exactly(5)).unwrap(), 5);
        assert_eq!(serde_json::to_value(range).unwrap(), "30000-100000");
        for bad in [
            "",
            "-",
            "5-",
            "-5",
            "9-5",
            "5-5",
            "1-2-3",
            "30k",
            "+5",
            "05",
            "1 - 2",
            "1.5",
            "99999999999",
        ] {
            assert!(Tokens::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_last_call_of_a_conversation_carries_what_was_said_before() {
        let longest = |shape: &str| {
            serde_saphyr::from_str::<Shape>(shape)
                .unwrap()
                .longest_call()
        };
        // A call that stands alone, whatever its calls share.
        assert_eq!(longest("{ prompt: 2000, output: 300 }"), 2300);
        assert_eq!(longest("{ prompt: 4000-30000, output: 500 }"), 30_500);
        assert_eq!(
            longest("{ prompt: 2000, sharedPrefix: 1500, output: 300 }"),
            2300
        );
        // Eight answers, and seven prompts more: 300 each beyond the start
        // they share, or an unknown length when they share none.
        assert_eq!(
            longest("{ prompt: 2300, sharedPrefix: 2000, output: 250, turns: 8, gap: 60s }"),
            2300 + 8 * 250 + 7 * 300
        );
        assert_eq!(
            longest("{ prompt: 1000-2300, output: 250, turns: 8, gap: 60s }"),
            2300 + 8 * 250
        );
        let most = u128::from(u32::MAX);
        assert_eq!(
            longest(&format!(
                "{{ prompt: 2-{most}, sharedPrefix: 1, output: {most}, turns: {most}, gap: 60s }}"
            )),
            most + most * most + (most - 1) * (most - 1)
        );
    }

    /// The longest names together, and the try of a Job after them, stay
    /// within what Kubernetes takes.
    #[test]
    fn the_longest_class_of_the_longest_model_fits_a_kubernetes_name() {
        let name = format!(
            "{}-{}-{}-3",
            "m".repeat(model::NAME_MAX),
            "5e4673b0",
            "c".repeat(CLASS_NAME_MAX)
        );
        assert_eq!(name.len(), Name::MAX);
        assert!(Name::new(name).is_ok());
    }
}
