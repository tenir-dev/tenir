// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Registry credentials from a file the person gives, and from nothing
//! else. The file is a Docker configuration whose `auths` hold the
//! credentials themselves, or a token file: one line, `<user>:<token>`.
//! Tenir reads the file alone: an entry left to a credential helper, by
//! `credsStore` or `credHelpers`, is refused with what to do, and no helper
//! and no keychain is ever asked.

use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oci_client::secrets::RegistryAuth;
use serde_json::{Map, Value, json};

/// A file of registry credentials, as read.
#[derive(Clone, PartialEq, Eq)]
pub enum AuthFile {
    /// A Docker configuration: its `auths`, and the helpers it names.
    DockerConfig(Map<String, Value>),
    /// A token file's user name and token.
    Token { user: String, token: String },
}

impl std::fmt::Debug for AuthFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the credentials themselves.
        match self {
            Self::DockerConfig(_) => f.write_str("AuthFile::DockerConfig"),
            Self::Token { .. } => f.write_str("AuthFile::Token"),
        }
    }
}

/// Credentials for one registry, as a file holds them.
#[derive(Clone, PartialEq, Eq)]
pub enum Entry {
    Basic { user: String, password: String },
    IdentityToken(String),
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Basic { user, .. } => write!(f, "Entry::Basic({user})"),
            Self::IdentityToken(_) => f.write_str("Entry::IdentityToken"),
        }
    }
}

impl Entry {
    pub fn registry_auth(&self) -> RegistryAuth {
        match self {
            Self::Basic { user, password } => RegistryAuth::Basic(user.clone(), password.clone()),
            Self::IdentityToken(token) => RegistryAuth::Bearer(token.clone()),
        }
    }

    /// The entry as a Docker configuration's `auths` holds it.
    fn as_docker(&self) -> Value {
        match self {
            Self::Basic { user, password } => {
                json!({ "auth": STANDARD.encode(format!("{user}:{password}")) })
            }
            Self::IdentityToken(token) => json!({ "identitytoken": token }),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthFileError {
    #[error("{path} cannot be read: {reason}")]
    Read { path: String, reason: String },
    #[error(
        "{path} is neither a Docker configuration with \"auths\" nor a token file, one line <user>:<token>: {reason}"
    )]
    Malformed { path: String, reason: String },
    #[error(
        "{path} leaves the credentials of {host} to the credential helper docker-credential-{helper}, and Tenir reads no helper and no keychain: give a file that holds them, a Docker configuration with {{\"auths\": {{\"{host}\": {{\"auth\": \"<base64 of user:token>\"}}}}}}, or a token file, one line <user>:<token>"
    )]
    Helper {
        path: String,
        host: String,
        helper: String,
    },
    #[error(
        "{path} has an entry for {host} with no user and password, and no identity token, that Tenir can read"
    )]
    Entry { path: String, host: String },
    #[error("{path} holds no credentials for {host}")]
    NoEntry { path: String, host: String },
}

/// Reads the credentials' file at `path`.
pub fn read(path: &Path) -> Result<AuthFile, AuthFileError> {
    let shown = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|e| AuthFileError::Read {
        path: shown.clone(),
        reason: e.kind().to_string(),
    })?;
    parse(&text).map_err(|reason| AuthFileError::Malformed {
        path: shown,
        reason,
    })
}

/// A Docker configuration, or a token file. The reason it is neither
/// never quotes the text.
pub fn parse(text: &str) -> Result<AuthFile, String> {
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        let value: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("it is not JSON: {:?}", e.classify()))?;
        let Value::Object(config) = value else {
            return Err("it is not a JSON object".to_owned());
        };
        if !["auths", "credsStore", "credHelpers"]
            .iter()
            .any(|key| config.contains_key(*key))
        {
            return Err("it is JSON without \"auths\"".to_owned());
        }
        if config.get("auths").is_some_and(|a| !a.is_object()) {
            return Err("its \"auths\" is not an object".to_owned());
        }
        return Ok(AuthFile::DockerConfig(config));
    }
    let mut lines = trimmed.lines();
    let line = lines.next().unwrap_or_default().trim();
    if lines.next().is_some() {
        return Err("a token file holds one line".to_owned());
    }
    match line.split_once(':') {
        Some((user, token))
            if !user.is_empty() && !token.is_empty() && !line.chars().any(char::is_whitespace) =>
        {
            Ok(AuthFile::Token {
                user: user.to_owned(),
                token: token.to_owned(),
            })
        }
        _ => Err("a token file's line is <user>:<token>".to_owned()),
    }
}

/// The key Docker files a registry's credentials under.
pub fn server_key(host: &str) -> &str {
    match host {
        "docker.io" | "index.docker.io" | "registry-1.docker.io" => "https://index.docker.io/v1/",
        other => other,
    }
}

/// The registry a key of `auths` names: without its scheme and path.
fn key_host(key: &str) -> &str {
    let rest = key
        .strip_prefix("https://")
        .or_else(|| key.strip_prefix("http://"))
        .unwrap_or(key);
    rest.split('/').next().unwrap_or(rest)
}

fn same_registry(key: &str, host: &str) -> bool {
    let wanted = key_host(server_key(host));
    let found = key_host(key);
    found == wanted || server_key(found) == server_key(host)
}

impl AuthFile {
    /// The credentials for `host`: `Ok(None)` when the file holds none for
    /// it. A token file holds credentials for whichever registry it was
    /// given for, so it answers for any host: give it only for one.
    pub fn entry(&self, path: &Path, host: &str) -> Result<Option<Entry>, AuthFileError> {
        let config = match self {
            Self::Token { user, token } => {
                return Ok(Some(Entry::Basic {
                    user: user.clone(),
                    password: token.clone(),
                }));
            }
            Self::DockerConfig(config) => config,
        };
        let helper = |helper: &str| AuthFileError::Helper {
            path: path.display().to_string(),
            host: host.to_owned(),
            helper: helper.to_owned(),
        };
        // A helper named for the registry is what Docker asks first.
        if let Some(helpers) = config.get("credHelpers").and_then(Value::as_object)
            && let Some((_, named)) = helpers.iter().find(|(k, _)| same_registry(k, host))
        {
            return Err(helper(named.as_str().unwrap_or("?")));
        }
        if let Some(found) = self.entries(host).find_map(inline) {
            return Ok(Some(found));
        }
        if let Some(store) = config.get("credsStore").and_then(Value::as_str) {
            return Err(helper(store));
        }
        if self.entries(host).next().is_some() {
            return Err(AuthFileError::Entry {
                path: path.display().to_string(),
                host: host.to_owned(),
            });
        }
        Ok(None)
    }

    /// The entries of `auths` for `host`.
    fn entries<'a>(&'a self, host: &'a str) -> impl Iterator<Item = &'a Value> {
        let auths = match self {
            Self::Token { .. } => None,
            Self::DockerConfig(config) => config.get("auths").and_then(Value::as_object),
        };
        auths
            .into_iter()
            .flatten()
            .filter(move |(key, _)| same_registry(key, host))
            .map(|(_, entry)| entry)
    }

    /// Whether the file says there is a sign-in for `host`. A `credsStore`
    /// alone says none: a sign-in that Docker puts there leaves an entry in
    /// `auths`, an empty one.
    pub fn names(&self, host: &str) -> bool {
        let Self::DockerConfig(config) = self else {
            return true;
        };
        self.entries(host).next().is_some()
            || config
                .get("credHelpers")
                .and_then(Value::as_object)
                .is_some_and(|helpers| helpers.keys().any(|key| same_registry(key, host)))
    }

    /// A Docker configuration that holds the credentials for `host` alone,
    /// as a `kubernetes.io/dockerconfigjson` Secret or `$DOCKER_CONFIG`
    /// takes it.
    pub fn docker_config_for(&self, path: &Path, host: &str) -> Result<String, AuthFileError> {
        let entry = self
            .entry(path, host)?
            .ok_or_else(|| AuthFileError::NoEntry {
                path: path.display().to_string(),
                host: host.to_owned(),
            })?;
        let mut auths = Map::new();
        auths.insert(server_key(host).to_owned(), entry.as_docker());
        Ok(json!({ "auths": auths }).to_string())
    }

    /// Every value in the file that is a secret, to hide by value in what
    /// is shown: passwords, tokens, and the `auth` fields that encode them.
    pub fn secret_values(&self) -> Vec<String> {
        match self {
            Self::Token { token, .. } => vec![token.clone()],
            Self::DockerConfig(config) => {
                let mut values = Vec::new();
                for entry in config
                    .get("auths")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flat_map(|a| a.values())
                {
                    for key in ["auth", "password", "identitytoken", "registrytoken"] {
                        if let Some(value) = entry.get(key).and_then(Value::as_str) {
                            values.push(value.to_owned());
                        }
                    }
                    if let Some(Entry::Basic { password, .. }) = inline(entry) {
                        values.push(password);
                    }
                }
                values
            }
        }
    }
}

/// The credentials an `auths` entry holds itself.
fn inline(entry: &Value) -> Option<Entry> {
    if let Some(auth) = entry
        .get("auth")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())
    {
        let decoded = STANDARD.decode(auth).ok()?;
        let decoded = String::from_utf8(decoded).ok()?;
        let (user, password) = decoded.split_once(':')?;
        return Some(Entry::Basic {
            user: user.to_owned(),
            password: password.trim_end_matches('\n').to_owned(),
        });
    }
    if let (Some(user), Some(password)) = (
        entry.get("username").and_then(Value::as_str),
        entry.get("password").and_then(Value::as_str),
    ) && !user.is_empty()
        && !password.is_empty()
    {
        return Some(Entry::Basic {
            user: user.to_owned(),
            password: password.to_owned(),
        });
    }
    entry
        .get("identitytoken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(|t| Entry::IdentityToken(t.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH: &str = "/home/a/registry.json";

    fn entry(text: &str, host: &str) -> Result<Option<Entry>, AuthFileError> {
        parse(text).expect("parsed").entry(Path::new(PATH), host)
    }

    #[test]
    fn an_auth_field_gives_basic_credentials() {
        // "probe:not-a-real-password"
        let found = entry(
            r#"{"auths":{"https://registry.example.net/v1/":{"auth":"cHJvYmU6bm90LWEtcmVhbC1wYXNzd29yZA=="}}}"#,
            "registry.example.net",
        );
        assert_eq!(
            found,
            Ok(Some(Entry::Basic {
                user: "probe".into(),
                password: "not-a-real-password".into()
            }))
        );
    }

    #[test]
    fn a_user_name_and_password_and_an_identity_token_are_read_too() {
        assert!(matches!(
            entry(
                r#"{"auths":{"r.example":{"username":"u","password":"p"}}}"#,
                "r.example"
            ),
            Ok(Some(Entry::Basic { .. }))
        ));
        assert_eq!(
            entry(
                r#"{"auths":{"r.example":{"identitytoken":"t0k"}}}"#,
                "r.example"
            ),
            Ok(Some(Entry::IdentityToken("t0k".into())))
        );
    }

    #[test]
    fn a_helper_is_refused_with_what_to_do_and_never_asked() {
        for text in [
            r#"{"auths":{"ghcr.io":{}},"credsStore":"desktop"}"#,
            r#"{"auths":{},"credHelpers":{"ghcr.io":"osxkeychain"}}"#,
            r#"{"auths":{"ghcr.io":{"auth":"dTpw"}},"credHelpers":{"ghcr.io":"osxkeychain"}}"#,
        ] {
            let error = entry(text, "ghcr.io").expect_err(text);
            assert!(matches!(error, AuthFileError::Helper { .. }), "{error:?}");
            let said = error.to_string();
            assert!(said.contains("reads no helper and no keychain"), "{said}");
            assert!(said.contains("<user>:<token>"), "{said}");
        }
        // Another registry's helper does not matter, and an inline entry
        // is read before the store.
        assert!(matches!(
            entry(
                r#"{"auths":{"ghcr.io":{"auth":"dTpw"}},"credsStore":"desktop","credHelpers":{"gcr.io":"gcloud"}}"#,
                "ghcr.io"
            ),
            Ok(Some(Entry::Basic { .. }))
        ));
    }

    #[test]
    fn a_token_file_is_one_line_user_colon_token() {
        assert_eq!(
            parse("robot:dckr_pat_abc\n"),
            Ok(AuthFile::Token {
                user: "robot".into(),
                token: "dckr_pat_abc".into()
            })
        );
        for wrong in ["dckr_pat_abc", ":t", "u:", "u:t\nmore", "u: t", ""] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
        let said = parse("just-a-token-never-shown").expect_err("no user");
        assert!(!said.contains("just-a-token-never-shown"), "{said}");
    }

    #[test]
    fn json_without_auths_is_refused() {
        assert!(parse(r#"{"type":"service_account"}"#).is_err());
        assert!(parse(r#"{"auths":[]}"#).is_err());
    }

    #[test]
    fn a_config_for_one_host_holds_that_host_alone() {
        let file = parse(
            r#"{"auths":{"ghcr.io":{"auth":"dTpw"},"registry.example.net":{"auth":"cHJvYmU6c2VjcmV0"}}}"#,
        )
        .expect("parsed");
        let one: Value = serde_json::from_str(
            &file
                .docker_config_for(Path::new(PATH), "registry.example.net")
                .expect("there"),
        )
        .expect("JSON");
        assert_eq!(
            one,
            json!({ "auths": { "registry.example.net": { "auth": "cHJvYmU6c2VjcmV0" } } })
        );
        let token = parse("robot:s3cret-token").expect("parsed");
        let one: Value = serde_json::from_str(
            &token
                .docker_config_for(Path::new(PATH), "docker.io")
                .expect("there"),
        )
        .expect("JSON");
        assert_eq!(
            one["auths"]["https://index.docker.io/v1/"]["auth"],
            STANDARD.encode("robot:s3cret-token")
        );
        assert!(matches!(
            file.docker_config_for(Path::new(PATH), "quay.io"),
            Err(AuthFileError::NoEntry { .. })
        ));
    }

    #[test]
    fn the_secrets_are_listed_and_never_debugged() {
        let file = parse(r#"{"auths":{"r.example":{"auth":"cHJvYmU6c2VjcmV0"}}}"#).expect("parsed");
        assert_eq!(file.secret_values(), ["cHJvYmU6c2VjcmV0", "secret"]);
        assert!(!format!("{file:?}").contains("cHJv"));
        let entry = file.entry(Path::new(PATH), "r.example").expect("read");
        assert!(!format!("{entry:?}").contains("secret"));
    }
}
