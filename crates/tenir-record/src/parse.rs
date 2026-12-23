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
    let misplaced = T::misplaced(&value);
    if !misplaced.is_empty() {
        return Err(misplaced);
    }
    let mut typed: T = serde_path_to_error::deserialize(value).map_err(|e| {
        let field = e.path().to_string();
        let field = if field == "." { String::new() } else { field };
        vec![FieldError::new(field, e.inner().to_string())]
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
    serde_saphyr::from_str(text).map_err(|e| FieldError::new("", format!("not valid YAML: {e}")))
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
