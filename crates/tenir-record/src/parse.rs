// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Reading record files: YAML syntax first, then the shape of the type with
//! the path of the field that does not fit, then the type's own meaning.

use std::fmt;

use serde::de::DeserializeOwned;

/// One thing wrong with a record file, at the path of the field it is about.
/// The path is empty when the error is about the whole document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

impl FieldError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.field.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.field, self.message)
        }
    }
}

impl std::error::Error for FieldError {}

/// A record type that checks its meaning after its shape has been read.
pub trait Validate {
    /// What the document holds that such a file has not, told before its
    /// shape is read, so that each field is named and answered with what to
    /// write instead. Nothing, for a type whose shape says enough.
    fn misplaced(document: &serde_json::Value) -> Vec<FieldError> {
        let _ = document;
        Vec::new()
    }

    /// Gives back what the document's text says and its fields, once read,
    /// do not: the order of a map's keys. Nothing, for most types.
    fn restore(&mut self, text: &str) -> Result<(), FieldError> {
        let _ = text;
        Ok(())
    }

    /// Every meaning error, each with the path of its field.
    fn validate(&self) -> Vec<FieldError>;
}

/// Reads one YAML document into `T` and checks its meaning. Unknown fields
/// are errors. A shape error stops at the first field that does not fit; the
/// meaning errors are all reported.
pub fn from_yaml<T: DeserializeOwned + Validate>(text: &str) -> Result<T, Vec<FieldError>> {
    let value = yaml_value(text).map_err(|e| vec![e])?;
    if !value.is_object() {
        return Err(vec![FieldError::new(
            "",
            "the file has no fields, and needs them, each as `name: value`",
        )]);
    }
    let misplaced = T::misplaced(&value);
    if !misplaced.is_empty() {
        return Err(misplaced);
    }
    let mut typed: T = serde_path_to_error::deserialize(value).map_err(|e| {
        let field = e.path().to_string();
        let field = if field == "." { String::new() } else { field };
        vec![FieldError::new(field, shape_words(&e.inner().to_string()))]
    })?;
    typed.restore(text).map_err(|e| vec![e])?;
    let errors = typed.validate();
    if errors.is_empty() {
        Ok(typed)
    } else {
        Err(errors)
    }
}

/// One YAML document, whatever its shape.
pub fn yaml_value(text: &str) -> Result<serde_json::Value, FieldError> {
    let is_empty = |line: &str| line.trim().is_empty() || line.trim_start().starts_with('#');
    if text.lines().all(is_empty) {
        return Err(FieldError::new(
            "",
            "the file is empty: nothing in it says what it is",
        ));
    }
    serde_saphyr::from_str(text)
        .map_err(|e| FieldError::new("", format!("not valid YAML: {}", yaml_words(&e))))
}

/// What of a file is not YAML, for who wrote the file: the line and what to
/// correct there. The parser's own words are for who calls it.
fn yaml_words(error: &serde_saphyr::Error) -> String {
    use serde_saphyr::{Error as E, MessageFormatter as _};
    let what = match error.original_error() {
        E::DuplicateMappingKey { key: Some(key), .. } => {
            format!("`{key}` is there twice: keep one of the two")
        }
        E::DuplicateMappingKey { .. } => "a key is there twice: keep one of the two".to_owned(),
        E::MultipleDocuments { .. } => {
            "a second document begins here, and a file of the record holds one: take out what is too much".to_owned()
        }
        E::NullIntoString { .. } => "a key is empty: write one before the `:`".to_owned(),
        E::Eof { .. } => "it ends before it is complete".to_owned(),
        error => {
            let said = serde_saphyr::UserMessageFormatter.format_message(error);
            match said.lines().next().unwrap_or_default() {
                "mapping values are not allowed in this context" => {
                    "a `:` has no place here: look at the spaces before it, or put the value in quotes"
                }
                "reference to unknown value" => {
                    "a `*` stands for a value with a name, and none has this one: put the text in quotes"
                }
                tab if tab.starts_with("tabs disallowed") => {
                    "a tab has no place here: use spaces"
                }
                said => said,
            }
            .to_owned()
        }
    };
    match error.location() {
        Some(at) => format!("line {}, column {}: {what}", at.line(), at.column()),
        None => what,
    }
}

/// What of a field does not fit, for who wrote the file: the names of this
/// program's own types are none of theirs.
fn shape_words(error: &str) -> String {
    let Some((found, expected)) = error.rsplit_once(", expected ") else {
        return error.to_owned();
    };
    if !found.starts_with("invalid ") {
        return error.to_owned();
    }
    let expected = match expected {
        "a sequence" => "a list",
        "string or map" => "a string",
        "a boolean" => "`true` or `false`",
        "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize" => {
            "a whole number"
        }
        "f32" | "f64" => "a number",
        named if named.starts_with("struct ") => "a map of its fields",
        named => named,
    };
    if expected == "a whole number"
        && let Some(number) = found.strip_prefix("invalid value: integer ")
    {
        let less = number.starts_with("`-");
        format!("{number} is too {}", if less { "small" } else { "large" })
    } else if found == "invalid type: null" {
        format!("it is empty, and needs {expected}")
    } else {
        format!("{found}, expected {expected}")
    }
}

/// Collects meaning errors under a common field path.
#[derive(Debug, Default)]
pub struct Errors(Vec<FieldError>);

impl Errors {
    pub fn push(&mut self, field: impl Into<String>, message: impl Into<String>) {
        self.0.push(FieldError::new(field, message));
    }

    pub fn extend(&mut self, more: impl IntoIterator<Item = FieldError>) {
        self.0.extend(more);
    }

    pub fn into_vec(self) -> Vec<FieldError> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::Scenario;
    use crate::workload::Workload;

    const WORDS: &str = "\
a key twice: not valid YAML: line 6, column 1: `team` is there twice: keep one of the two
a second document: not valid YAML: line 7, column 1: a second document begins here, and a file of the record holds one: take out what is too much
nothing: the file is empty: nothing in it says what it is
a comment alone: the file is empty: nothing in it says what it is
an empty document: the file has no fields, and needs them, each as `name: value`
an empty value: team: it is empty, and needs a string
an empty key: not valid YAML: line 6, column 1: a key is empty: write one before the `:`
not closed: not valid YAML: line 6, column 8: unclosed bracket '['
not closed, by a brace: not valid YAML: line 6, column 8: unclosed bracket '{'
two on a line: not valid YAML: line 6, column 9: a `:` has no place here: look at the spaces before it, or put the value in quotes
a tab: not valid YAML: line 7, column 2: a tab has no place here: use spaces
too far in: not valid YAML: line 6, column 8: a `:` has no place here: look at the spaces before it, or put the value in quotes
an alias of nothing: not valid YAML: line 6, column 8: a `*` stands for a value with a name, and none has this one: put the text in quotes
a list: the file has no fields, and needs them, each as `name: value`
words: the file has no fields, and needs them, each as `name: value`
a word where a map goes: reach: invalid type: string \"all\", expected a map of its fields
a word where a list goes: reach.hosts: invalid type: string \"a.b\", expected a list
a word where a number goes: allocation.atOnce: invalid type: string \"many\", expected a whole number
less than none: allocation.atOnce: `-1` is too small
more than there can be: allocation.atOnce: `5000000000` is too large
no type: type: missing field `type`: write `task`, `agent`, `model` or `service`
an empty type: type: missing field `type`: write `task`, `agent`, `model` or `service`
a type misspelt: type: unknown variant `tsak`, expected one of `task`, `agent`, `model`, `service`
a type that is none: type: invalid type: integer `3`, expected a string
a field that is not there: gpu: unknown field `gpu`, expected one of `kind`, `version`, `type`, `team`, `image`, `model`, `run`, `serve`, `settings`, `traffic`, `keep`, `reach`, `pass`, `allocation`, `askFirst`, `whileOpen`
a scenario: missing field `version`
";

    /// Why a file does not read is for who wrote it: the line, and what to
    /// correct there.
    #[test]
    fn what_does_not_read_is_said_for_who_wrote_it() {
        let words = |text: &str| match from_yaml::<Workload>(text) {
            Ok(_) => "it reads".to_owned(),
            Err(errors) => errors[0].to_string(),
        };
        let task = "kind: Workload\nversion: v1alpha1\ntype: task\nteam: growth\nimage: x/y:1\n";
        let mut all = String::new();
        for (case, text) in [
            ("a key twice", format!("{task}team: ops\n")),
            ("a second document", format!("{task}---\n{task}")),
            ("nothing", String::new()),
            ("a comment alone", "# to do\n\n".to_owned()),
            ("an empty document", "---\n".to_owned()),
            ("an empty value", task.replace("growth", "")),
            ("an empty key", format!("{task}: 1\n")),
            ("not closed", format!("{task}reach: [\n")),
            ("not closed, by a brace", format!("{task}reach: {{\n")),
            ("two on a line", format!("{task}reach: a: b\n")),
            ("a tab", format!("{task}reach:\n\thosts: []\n")),
            ("too far in", format!("{task}  reach: {{}}\n")),
            ("an alias of nothing", format!("{task}reach: *x\n")),
            ("a list", "- a\n".to_owned()),
            ("words", "hello\n".to_owned()),
            ("a word where a map goes", format!("{task}reach: all\n")),
            (
                "a word where a list goes",
                format!("{task}reach: {{ hosts: a.b }}\n"),
            ),
            (
                "a word where a number goes",
                format!("{task}allocation: {{ cpu: 1, memory: 1Gi, atOnce: many }}\n"),
            ),
            (
                "less than none",
                format!("{task}allocation: {{ cpu: 1, memory: 1Gi, atOnce: -1 }}\n"),
            ),
            (
                "more than there can be",
                format!("{task}allocation: {{ cpu: 1, memory: 1Gi, atOnce: 5000000000 }}\n"),
            ),
            ("no type", task.replace("type: task\n", "")),
            ("an empty type", task.replace("task", "")),
            ("a type misspelt", task.replace("task", "tsak")),
            ("a type that is none", task.replace("task", "3")),
            ("a field that is not there", format!("{task}gpu: 1\n")),
        ] {
            all.push_str(&format!("{case}: {}\n", words(&text)));
        }
        let scenario = from_yaml::<Scenario>("kind: Scenario\n").unwrap_err();
        all.push_str(&format!("a scenario: {}\n", scenario[0]));
        for advice in ["Option", "struct ", "from_", "Policy"] {
            assert!(!all.contains(advice), "{advice}: {all}");
        }
        assert_eq!(all, WORDS);
    }
}
