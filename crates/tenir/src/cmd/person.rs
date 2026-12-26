// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! Who runs a command. On a record on this machine, as the suite keeps it,
//! `--as` names them. On GitHub, it is the person `tenir login` signed in,
//! with their own token. A token for automation is read only when it is set
//! on purpose, in `--token` or `TENIR_GITHUB_TOKEN`, with `--as`.

use anyhow::{Context, anyhow};
use tenir_record::values::Login;

/// The person on a local record.
pub fn local(login: Option<&str>) -> anyhow::Result<Login> {
    let login = login.context("--as names who you are on a record in a folder")?;
    Login::parse(login).map_err(|e| anyhow!("--as: {e}"))
}

/// The person on GitHub, and their token: from the sign-in made with the
/// cluster's app, unless one is given. A token given with `--as` must
/// be that person's: GitHub says whose it is.
pub async fn github(
    api: &str,
    login: Option<&str>,
    token: Option<&str>,
    whose: &super::login::Whose,
) -> anyhow::Result<(Login, String)> {
    match (login, token) {
        (Some(login), Some(token)) => {
            let login = Login::parse(login).map_err(|e| anyhow!("--as: {e}"))?;
            let owner = owner(api, token).await?;
            if !login.matches(&owner) {
                anyhow::bail!(
                    "the token is {owner}'s, not {login}'s: --as names whose token it is"
                );
            }
            return Ok((login, token.to_owned()));
        }
        (None, Some(_)) => anyhow::bail!("--as names whose token TENIR_GITHUB_TOKEN is"),
        _ => {}
    }
    let sign_in = super::login::identity(whose).await?;
    Ok((
        Login::parse(&sign_in.login).map_err(|e| anyhow!("the sign-in's login: {e}"))?,
        sign_in.token,
    ))
}

/// The login a token belongs to, as GitHub says.
async fn owner(api: &str, token: &str) -> anyhow::Result<String> {
    let user: serde_json::Value = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()?
        .get(format!("{}/user", api.trim_end_matches('/')))
        .bearer_auth(token)
        .header("user-agent", "tenir")
        .send()
        .await
        .context("asking GitHub whose the token is")?
        .error_for_status()
        .context("asking GitHub whose the token is")?
        .json()
        .await?;
    user["login"]
        .as_str()
        .map(str::to_owned)
        .context("GitHub names no login for the token")
}

#[cfg(test)]
mod tests {
    use super::super::login::Whose;
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// `--as` with a token is checked against the token's owner.
    #[tokio::test]
    async fn as_must_name_the_token_s_owner() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .and(header("authorization", "Bearer ghp_mallory_s_token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "login": "mallory" })),
            )
            .mount(&server)
            .await;
        let found = github(
            &server.uri(),
            Some("alice"),
            Some("ghp_mallory_s_token"),
            &Whose::Current,
        )
        .await;
        assert!(
            found.as_ref().is_err_and(|e| e
                .to_string()
                .contains("the token is mallory's, not alice's")),
            "{:?}",
            found.map(|(l, _)| l.to_string())
        );
        let found = github(
            &server.uri(),
            Some("mallory"),
            Some("ghp_mallory_s_token"),
            &Whose::Current,
        )
        .await
        .unwrap();
        assert_eq!(found.0.as_str(), "mallory");
    }
}
