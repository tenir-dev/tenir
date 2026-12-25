// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A checkpoint on the Hugging Face hub, over HTTPS.
//!
//! The hub keeps large files on other hosts and redirects to them. Tenir
//! follows its redirects itself, so that the token goes to the hub's own
//! host and to no other.

use std::fmt;
use std::future::Future;
use std::time::{Duration, Instant};

use reqwest::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONTENT_RANGE, HeaderValue, LINK, LOCATION, RANGE,
};
use reqwest::{Response, StatusCode, Url};
use serde::Deserialize;

use super::source::{FILES_MAX, File, Source, SourceError, is_whole};
use crate::draft::shown;

const HUB: &str = "https://huggingface.co";

const CONNECT_WITHIN: Duration = Duration::from_secs(10);
/// How long one request may take, its body included.
const ANSWER_WITHIN: Duration = Duration::from_secs(30);
/// How often a request that gets no usable answer is sent, in all.
const TRIES: u32 = 3;
/// The wait before the second try. It doubles for the third.
const PAUSE: Duration = Duration::from_secs(1);
/// How long the body of a whole file may take. What bounds it is that no part
/// of it may take longer than [`ANSWER_WITHIN`].
const FILE_WITHIN: Duration = Duration::from_secs(24 * 3_600);
const REDIRECTS_MAX: usize = 5;

/// The most of an answer about a revision, or of one page of a list.
const LIST_BYTES_MAX: u64 = 4 << 20;
/// The most pages of a list of files. The hub puts up to 1,000 on a page.
const PAGES_MAX: usize = FILES_MAX / 1_000;

/// Why a repository on the hub cannot be asked for at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NotUsable {
    #[error(
        "{0} is not the full name of a model on Hugging Face; write the model's full name, as `owner/model`, from its page"
    )]
    Name(String),
    /// It says nothing of what is in the token.
    #[error(
        "the Hugging Face token that Tenir was given holds characters no token has; ask ops to set it again"
    )]
    Token,
    #[error("Tenir could not set up its connection to Hugging Face: {0}")]
    Client(String),
}

/// How a hub that gives no usable answer is asked again.
#[derive(Debug, Clone, Copy)]
pub(super) struct Patience {
    /// How often a request is sent, in all.
    tries: u32,
    /// The wait before the next try. It doubles each time, up to `longest`.
    pause: Duration,
    longest: Duration,
    /// When the hub says how long to wait, Tenir waits that long until this
    /// time, and such a try is not counted. With none, it never does.
    until: Option<Instant>,
}

impl Patience {
    /// While a person waits for the answer.
    const SHORT: Self = Self {
        tries: TRIES,
        pause: PAUSE,
        longest: Duration::MAX,
        until: None,
    };

    /// While nobody waits: about a quarter of an hour, and as long as the hub
    /// asks for until `until`.
    pub(super) fn long(until: Instant) -> Self {
        Self {
            tries: 20,
            pause: PAUSE,
            longest: Duration::from_secs(60),
            until: Some(until),
        }
    }

    /// How long to wait before the request that ended with `lost` is sent
    /// again. None when it is not worth it.
    fn after(&mut self, lost: &Lost) -> Option<Duration> {
        if !matches!(
            lost.error,
            SourceError::NoAnswer(_) | SourceError::SlowDown(_)
        ) {
            return None;
        }
        if let (Some(until), Some(wait)) = (self.until, lost.wait)
            && wait > self.pause
        {
            let then = Instant::now().checked_add(wait);
            return then.is_some_and(|then| then <= until).then_some(wait);
        }
        self.tries = self.tries.saturating_sub(1);
        if self.tries == 0 {
            return None;
        }
        let pause = self.pause;
        self.pause = pause.saturating_mul(2).min(self.longest);
        Some(pause)
    }

    /// Waits before the next try, or gives back why there is none.
    pub(super) async fn wait(&mut self, lost: impl Into<Lost>) -> Result<(), SourceError> {
        let lost = lost.into();
        match self.after(&lost) {
            Some(pause) => {
                tokio::time::sleep(pause).await;
                Ok(())
            }
            None => Err(lost.why()),
        }
    }
}

/// A request that got no usable answer.
#[derive(Debug)]
pub(super) struct Lost {
    error: SourceError,
    /// How long the answer asks Tenir to wait.
    wait: Option<Duration>,
}

impl Lost {
    /// It says for how long the answer asks to wait, too.
    fn why(self) -> SourceError {
        let Some(wait) = self.wait else {
            return self.error;
        };
        let and = |detail| format!("{detail} and asks to wait {} s", wait.as_secs());
        match self.error {
            SourceError::NoAnswer(detail) => SourceError::NoAnswer(and(detail)),
            SourceError::SlowDown(detail) => SourceError::SlowDown(and(detail)),
            error => error,
        }
    }
}

impl From<SourceError> for Lost {
    fn from(error: SourceError) -> Self {
        Self { error, wait: None }
    }
}

/// One repository on the hub.
#[derive(Clone)]
pub struct Hub {
    client: reqwest::Client,
    hub: Url,
    owner: String,
    model: String,
    name: String,
    token: Option<HeaderValue>,
    patience: Patience,
}

/// It shows that there is a token, and never the token.
impl fmt::Debug for Hub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hub")
            .field("hub", &self.hub.as_str())
            .field("name", &self.name)
            .field("has_token", &self.token.is_some())
            .finish_non_exhaustive()
    }
}

/// Whether `part` can be one half of a repository's name.
fn names(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= 96
        && part != "."
        && part != ".."
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl Hub {
    /// The repository `name`, as `owner/model`, read with `token` if there
    /// is one.
    pub fn new(name: &str, token: Option<&str>) -> Result<Self, NotUsable> {
        let (owner, model) = name
            .split_once('/')
            .filter(|(owner, model)| names(owner) && names(model))
            .ok_or_else(|| NotUsable::Name(shown(name)))?;
        let token = match token.map(str::trim).filter(|t| !t.is_empty()) {
            None => None,
            Some(token) => {
                let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| NotUsable::Token)?;
                value.set_sensitive(true);
                Some(value)
            }
        };
        tenir_cluster::tls();
        let client = reqwest::Client::builder()
            .user_agent("tenir")
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_WITHIN)
            .timeout(ANSWER_WITHIN)
            .build()
            .map_err(|e| NotUsable::Client(e.without_url().to_string()))?;
        Ok(Self {
            client,
            hub: Url::parse(HUB).map_err(|e| NotUsable::Client(e.to_string()))?,
            owner: owner.into(),
            model: model.into(),
            name: name.into(),
            token,
            patience: Patience::SHORT,
        })
    }

    /// The same repository, asked again as `patience` says.
    pub(super) fn patient(mut self, patience: Patience) -> Self {
        self.patience = patience;
        self
    }

    pub(super) fn patience(&self) -> Patience {
        self.patience
    }

    /// A stand-in for the hub, asked again without a wait.
    #[cfg(test)]
    pub(super) fn at(mut self, hub: &str) -> Self {
        self.hub = Url::parse(hub).unwrap();
        self.patience.pause = Duration::ZERO;
        self.patience.longest = Duration::ZERO;
        self
    }

    /// The address of `parts` under the hub, each one a single segment
    /// whatever is in it.
    fn url(&self, before: &[&str], after: &[&str]) -> Url {
        let mut url = self.hub.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty()
                .extend(before)
                .extend([&self.owner, &self.model])
                .extend(after);
        }
        url
    }

    fn file(&self, commit: &str, path: &str) -> Url {
        let mut after = vec!["resolve", commit];
        after.extend(path.split('/'));
        self.url(&[], &after)
    }

    /// Sends a request until it gets an answer that `read` can use, for as
    /// long as this hub's [`Patience`] lasts.
    async fn get<T>(
        &self,
        url: Url,
        range: Option<(u64, u64)>,
        at_most: u64,
        read: impl Fn(Answer) -> Result<T, SourceError>,
    ) -> Result<T, SourceError> {
        let mut patience = self.patience;
        loop {
            let answer = match self.ask(url.clone(), range, ANSWER_WITHIN).await {
                Ok(answer) if range.is_some() && !is_part(&answer) => Err(another_part().into()),
                Ok(answer) => Answer::of(answer, at_most).await.map_err(Lost::from),
                Err(lost) => Err(lost),
            };
            match answer.and_then(|answer| read(answer).map_err(Lost::from)) {
                Ok(read) => return Ok(read),
                Err(lost) => patience.wait(lost).await?,
            }
        }
    }

    /// The `len` bytes of a file from byte `start`, as they come, or the whole
    /// file where a host gives no parts: [`Body::from`] says which. The hub is
    /// asked for them as [`Self::get`] asks. What is lost after that is for
    /// the caller to ask for again.
    pub(super) async fn open(
        &self,
        commit: &str,
        path: &str,
        start: u64,
        len: u64,
    ) -> Result<Body, SourceError> {
        let url = self.file(commit, path);
        let range = (start > 0).then_some((start, len));
        let mut patience = self.patience;
        loop {
            match self.ask(url.clone(), range, FILE_WITHIN).await {
                Ok(answer) => {
                    let from = if is_part(&answer) { start } else { 0 };
                    return Ok(Body { answer, from });
                }
                Err(lost) => patience.wait(lost).await.map_err(on_a_file)?,
            }
        }
    }

    /// Sends one request, and follows it to the answer. All of the answer has
    /// to come `within`. An answer to a `range` can still be the whole file.
    async fn ask(
        &self,
        mut url: Url,
        range: Option<(u64, u64)>,
        within: Duration,
    ) -> Result<Response, Lost> {
        for _ in 0..=REDIRECTS_MAX {
            let on_hub = url.origin() == self.hub.origin();
            // An answer that is compressed would not have the range asked for.
            let mut ask = self
                .client
                .get(url.clone())
                .timeout(within)
                .header(ACCEPT_ENCODING, "identity");
            if let (true, Some(token)) = (on_hub, &self.token) {
                ask = ask.header(AUTHORIZATION, token.clone());
            }
            if let Some((start, len)) = range {
                let last = start.saturating_add(len).saturating_sub(1);
                ask = ask.header(RANGE, format!("bytes={start}-{last}"));
            }
            let answer = in_time(ask.send()).await?;
            let status = answer.status();
            if status.is_redirection() {
                url = self.redirected(&url, answer.headers().get(LOCATION))?;
                continue;
            }
            if !status.is_success() {
                // Another host's refusal says nothing of the repository: a
                // link the hub signed can have expired, and the next try
                // gets a new one.
                let error = if on_hub {
                    refused(&answer, self.token.is_some())
                } else {
                    no_use("the files' host", status)
                };
                let wait = asks_to_wait(&answer);
                return Err(Lost { error, wait });
            }
            if let Some((start, _)) = range
                && status != StatusCode::OK
            {
                let from = format!("bytes {start}-");
                let given = answer.headers().get(CONTENT_RANGE);
                if !is_part(&answer)
                    || !given.is_some_and(|given| given.as_bytes().starts_with(from.as_bytes()))
                {
                    return Err(another_part().into());
                }
            }
            return Ok(answer);
        }
        Err(no_answer("too many redirects").into())
    }

    /// Where an answer from `from` sends Tenir on to.
    fn redirected(&self, from: &Url, to: Option<&HeaderValue>) -> Result<Url, SourceError> {
        let to = to
            .and_then(|to| to.to_str().ok())
            .and_then(|to| from.join(to).ok())
            .ok_or_else(|| no_answer("a redirect to nowhere"))?;
        if to.scheme() != "https" && self.hub.scheme() == "https" {
            return Err(no_answer("a redirect to an address without TLS"));
        }
        Ok(to)
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        url: Url,
    ) -> Result<(T, Option<String>), SourceError> {
        let read = |answer: Answer| {
            serde_json::from_slice(&answer.body)
                .map(|value| (value, answer.next))
                .map_err(|_| no_answer("the answer is not the JSON it should be"))
        };
        match self.get(url, None, LIST_BYTES_MAX, read).await {
            Err(SourceError::TooLarge) => Err(no_answer("the answer is too long")),
            answer => answer,
        }
    }
}

/// A whole answer.
struct Answer {
    body: Vec<u8>,
    /// The address of the next page, when there is one.
    next: Option<String>,
}

impl Answer {
    async fn of(mut answer: Response, at_most: u64) -> Result<Self, SourceError> {
        if answer.content_length().is_some_and(|len| len > at_most) {
            return Err(SourceError::TooLarge);
        }
        let next = answer
            .headers()
            .get_all(LINK)
            .iter()
            .filter_map(|link| link.to_str().ok())
            .flat_map(|links| links.split(','))
            .find_map(|link| {
                let (address, about) = link.trim().strip_prefix('<')?.split_once('>')?;
                about.contains(r#"rel="next""#).then(|| address.to_owned())
            });
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(lost)? {
            if (body.len() + chunk.len()) as u64 > at_most {
                return Err(SourceError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Self { body, next })
    }
}

/// The content of a file, as it comes.
pub(super) struct Body {
    answer: Response,
    /// The byte of the file that it starts at.
    pub from: u64,
}

impl Body {
    /// How many bytes the answer says that it has.
    pub(super) fn len(&self) -> Option<u64> {
        self.answer.content_length()
    }

    /// Adds the next bytes to `to`. It is false at the end.
    pub(super) async fn next(&mut self, to: &mut Vec<u8>) -> Result<bool, SourceError> {
        let chunk = in_time(self.answer.chunk()).await?;
        if let Some(chunk) = &chunk {
            to.extend_from_slice(chunk);
        }
        Ok(chunk.is_some())
    }
}

/// What the network gives within [`ANSWER_WITHIN`].
async fn in_time<T>(
    asked: impl Future<Output = Result<T, reqwest::Error>>,
) -> Result<T, SourceError> {
    match tokio::time::timeout(ANSWER_WITHIN, asked).await {
        Ok(answer) => answer.map_err(lost),
        Err(_) => Err(no_answer(LATE)),
    }
}

const LATE: &str = "no answer in time";

fn no_answer(why: impl Into<String>) -> SourceError {
    SourceError::NoAnswer(why.into())
}

/// Whether an answer is a part of a file, and not the whole one.
fn is_part(answer: &Response) -> bool {
    answer.status() == StatusCode::PARTIAL_CONTENT
}

fn another_part() -> SourceError {
    no_answer("not the part of the file that was asked for")
}

/// A request that failed on its way. The error's address is left out: a
/// link to a file is signed, and whoever has it can read the file.
fn lost(e: reqwest::Error) -> SourceError {
    no_answer(if e.is_timeout() {
        LATE.to_owned()
    } else {
        e.without_url().to_string()
    })
}

/// An answer that says nothing of the file or the repository.
fn no_use(who: &str, status: StatusCode) -> SourceError {
    let said = format!("{who} answered {}", status.as_u16());
    if status == StatusCode::TOO_MANY_REQUESTS {
        SourceError::SlowDown(said)
    } else {
        SourceError::NoAnswer(said)
    }
}

/// How long an answer asks to wait: in `Retry-After`, or as the hub says it
/// when it was asked too often, such as `RateLimit: "resolvers";r=0;t=127`.
fn asks_to_wait(answer: &Response) -> Option<Duration> {
    let header = |name: &str| answer.headers().get(name)?.to_str().ok();
    let seconds = |text: &str| text.trim().parse::<u32>().ok();
    let limit = || {
        let limit = (answer.status() == StatusCode::TOO_MANY_REQUESTS)
            .then(|| header("ratelimit"))
            .flatten()?;
        let resets = limit.split([';', ',']).map(str::trim);
        resets.filter_map(|p| seconds(p.strip_prefix("t=")?)).max()
    };
    let wait = header("retry-after").and_then(seconds).or_else(limit)?;
    Some(Duration::from_secs(wait.into()))
}

/// What the hub's refusal means. It names the reason in a header. For a
/// repository that is not there, or is private, it asks for a sign-in and
/// names none. A 401 to one who sent a token is read as a token that is not
/// accepted, whatever else it says: so the hub answers one that it does not
/// know, and by its client's words it says 403 or 404 of what a known account
/// may not see.
fn refused(answer: &Response, with_token: bool) -> SourceError {
    let header = |name: &str| {
        answer
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    };
    match (answer.status().as_u16(), header("x-error-code")) {
        (401, _) if with_token => SourceError::CredentialRefused,
        (_, "GatedRepo") => SourceError::Gated,
        (_, "RepoNotFound") => SourceError::NoRepository,
        (_, "RevisionNotFound") => SourceError::NoRevision,
        (_, "EntryNotFound") => SourceError::NoFile,
        (401 | 403 | 404, _) => SourceError::NoRepository,
        _ => no_use("the hub", answer.status()),
    }
}

/// A refusal to read a file of a repository whose commit the hub gave: the
/// repository is there, so what is missing is access to its files.
fn on_a_file(e: SourceError) -> SourceError {
    match e {
        SourceError::NoRepository => SourceError::Gated,
        e => e,
    }
}

#[derive(Deserialize)]
struct Revision {
    sha: String,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    #[serde(default)]
    size: u64,
    oid: String,
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    oid: String,
}

impl Entry {
    fn file(self) -> Option<File> {
        (self.kind == "file").then(|| File {
            path: self.path,
            size: self.size,
            hash: match self.lfs {
                Some(lfs) => format!("sha256:{}", lfs.oid),
                None => format!("git:{}", self.oid),
            },
        })
    }
}

/// The hub's answer to a request for a list of files, as files.
#[cfg(test)]
pub(super) fn listed(json: &str) -> Vec<File> {
    let entries: Vec<Entry> = serde_json::from_str(json).unwrap();
    entries.into_iter().filter_map(Entry::file).collect()
}

impl Source for Hub {
    fn name(&self) -> &str {
        &self.name
    }

    fn has_credential(&self) -> bool {
        self.token.is_some()
    }

    async fn commit(&self, revision: &str) -> Result<String, SourceError> {
        // A path cannot hold these: they would name another address.
        if matches!(revision, "" | "." | "..") {
            return Err(SourceError::NoRevision);
        }
        let mut url = self.url(&["api", "models"], &["revision", revision]);
        url.set_query(Some("expand[]=sha"));
        let (found, _) = self.json::<Revision>(url).await?;
        if found.sha.len() == 40 && found.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(found.sha)
        } else {
            Err(no_answer("the answer names no commit"))
        }
    }

    async fn files(&self, commit: &str) -> Result<Vec<File>, SourceError> {
        let mut url = self.url(&["api", "models"], &["tree", commit]);
        url.set_query(Some("recursive=true"));
        let mut files = Vec::new();
        for _ in 0..PAGES_MAX {
            let (page, next) = self.json::<Vec<Entry>>(url.clone()).await?;
            files.extend(page.into_iter().filter_map(Entry::file));
            if files.len() > FILES_MAX {
                return Err(SourceError::TooManyFiles);
            }
            let Some(next) = next else {
                return Ok(files);
            };
            url = url
                .join(&next)
                .ok()
                .filter(|next| next.origin() == self.hub.origin())
                .ok_or_else(|| no_answer("the list's next page is on another host"))?;
        }
        Err(SourceError::TooManyFiles)
    }

    async fn read(&self, commit: &str, file: &File, at_most: u64) -> Result<Vec<u8>, SourceError> {
        if file.size > at_most {
            return Err(SourceError::TooLarge);
        }
        let other = || no_answer("another content than the hub lists for the file");
        let read = |answer: Answer| {
            if is_whole(file, &answer.body) {
                Ok(answer.body)
            } else {
                Err(other())
            }
        };
        match self
            .get(self.file(commit, &file.path), None, at_most, read)
            .await
        {
            // It is listed as smaller.
            Err(SourceError::TooLarge) => Err(other()),
            answer => answer.map_err(on_a_file),
        }
    }

    async fn range(
        &self,
        commit: &str,
        path: &str,
        start: u64,
        len: u64,
    ) -> Result<Vec<u8>, SourceError> {
        let read = |answer: Answer| {
            if answer.body.len() as u64 == len {
                Ok(answer.body)
            } else {
                Err(no_answer("less of the file than was asked for"))
            }
        };
        self.get(self.file(commit, path), Some((start, len)), len, read)
            .await
            .map_err(on_a_file)
    }
}

#[cfg(test)]
mod tests {
    use super::super::source::hex;
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN: &str = "a-token-that-stays-on-the-hub";
    const COMMIT: &str = "12fd25f77366fa6b3b4b768ec3050bf629380bac";
    const NAME: &str = "HuggingFaceTB/SmolLM2-135M-Instruct";

    async fn serves(server: &MockServer, at: &str, answer: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(answer)
            .mount(server)
            .await;
    }

    fn at(server: &MockServer, token: Option<&str>) -> Hub {
        Hub::new(NAME, token).unwrap().at(&server.uri())
    }

    /// Whether each request the server got carried a token.
    async fn tokens(server: &MockServer) -> Vec<bool> {
        let got = server.received_requests().await.unwrap();
        got.iter()
            .map(|r| r.headers.contains_key("authorization"))
            .collect()
    }

    /// `config.json` as the hub lists it with this content.
    fn config(content: &[u8]) -> File {
        let mut blob = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
        blob.update(format!("blob {}\0", content.len()).as_bytes());
        blob.update(content);
        File {
            path: "config.json".into(),
            size: content.len() as u64,
            hash: format!("git:{}", hex(blob.finish().as_ref())),
        }
    }

    fn resolve(file: &str) -> String {
        format!("/{NAME}/resolve/{COMMIT}/{file}")
    }

    #[tokio::test]
    async fn a_revision_becomes_its_commit() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/api/models/{NAME}/revision/refs%2Fpr%2F1")))
            .and(query_param("expand[]", "sha"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(format!(r#"{{"id":"{NAME}","sha":"{COMMIT}"}}"#)),
            )
            .mount(&server)
            .await;
        let hub = at(&server, None);
        assert_eq!(hub.commit("refs/pr/1").await.unwrap(), COMMIT);
        assert_eq!(hub.commit("..").await, Err(SourceError::NoRevision));
    }

    #[tokio::test]
    async fn a_list_is_read_page_by_page() {
        let server = MockServer::start().await;
        let tree = format!("/api/models/{NAME}/tree/{COMMIT}");
        Mock::given(method("GET"))
            .and(path(tree.as_str()))
            .and(query_param("cursor", "two"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"type":"file","oid":"ef","size":9,"path":"w","lfs":{"oid":"ab","size":9,"pointerSize":1}}]"#,
            ))
            .with_priority(1)
            .mount(&server)
            .await;
        let next = format!(r#"<{}{tree}?cursor=two>; rel="next""#, server.uri());
        serves(
            &server,
            &tree,
            ResponseTemplate::new(200)
                .insert_header("link", next.as_str())
                .set_body_string(
                    r#"[{"type":"directory","oid":"aa","size":0,"path":"onnx"},
                        {"type":"file","oid":"cd","size":3,"path":"onnx/x"}]"#,
                ),
        )
        .await;
        let files = at(&server, None).files(COMMIT).await.unwrap();
        let read: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.size, f.hash.as_str()))
            .collect();
        assert_eq!(read, [("onnx/x", 3, "git:cd"), ("w", 9, "sha256:ab")]);
    }

    #[tokio::test]
    async fn a_list_without_an_end_is_too_many_files() {
        let server = MockServer::start().await;
        let tree = format!("/api/models/{NAME}/tree/{COMMIT}");
        let next = format!(r#"<{}{tree}?cursor=more>; rel="next""#, server.uri());
        let page = ResponseTemplate::new(200)
            .insert_header("link", next.as_str())
            .set_body_string("[]");
        serves(&server, &tree, page).await;
        let files = at(&server, None).files(COMMIT).await;
        assert_eq!(files, Err(SourceError::TooManyFiles));
        assert_eq!(tokens(&server).await.len(), PAGES_MAX);
    }

    #[tokio::test]
    async fn a_list_that_goes_on_elsewhere_is_not_followed() {
        let (server, elsewhere) = (MockServer::start().await, MockServer::start().await);
        let tree = format!("/api/models/{NAME}/tree/{COMMIT}");
        let next = format!(r#"<{}{tree}>; rel="next""#, elsewhere.uri());
        let page = ResponseTemplate::new(200)
            .insert_header("link", next.as_str())
            .set_body_string("[]");
        serves(&server, &tree, page).await;
        let files = at(&server, Some(TOKEN)).files(COMMIT).await;
        let e = no_answer("the list's next page is on another host");
        assert_eq!(files, Err(e));
        assert!(tokens(&elsewhere).await.is_empty());
    }

    #[test]
    fn a_redirect_never_leaves_tls() {
        let hub = Hub::new(NAME, None).unwrap();
        let to = |to: &str| {
            let to = HeaderValue::from_str(to).unwrap();
            hub.redirected(&hub.hub, Some(&to)).map(String::from)
        };
        assert_eq!(to("/moved").unwrap(), format!("{HUB}/moved"));
        assert_eq!(to("https://cdn.test/w").unwrap(), "https://cdn.test/w");
        let bare = no_answer("a redirect to an address without TLS");
        for without in ["http://cdn.test/w", "http://huggingface.co/w", "ftp://x/w"] {
            assert_eq!(to(without), Err(bare.clone()), "{without}");
        }
        let nowhere = hub.redirected(&hub.hub, None);
        assert_eq!(nowhere, Err(no_answer("a redirect to nowhere")));
    }

    /// The hub redirects a large file to another host. The token goes to
    /// the hub, again after a redirect on the hub itself, and never there.
    #[tokio::test]
    async fn the_token_stays_on_the_hub() {
        let hub = MockServer::start().await;
        let elsewhere = MockServer::start().await;
        serves(
            &hub,
            &resolve("w"),
            ResponseTemplate::new(307).insert_header("location", "/moved"),
        )
        .await;
        let there = format!("{}/signed?by=the-hub", elsewhere.uri());
        serves(
            &hub,
            "/moved",
            ResponseTemplate::new(302).insert_header("location", there.as_str()),
        )
        .await;
        serves(
            &elsewhere,
            "/signed",
            ResponseTemplate::new(206)
                .insert_header("content-range", "bytes 2-4/9")
                .set_body_string("abc"),
        )
        .await;

        let source = at(&hub, Some(TOKEN));
        assert_eq!(source.range(COMMIT, "w", 2, 3).await.unwrap(), b"abc");
        assert_eq!(tokens(&hub).await, [true, true]);
        assert_eq!(tokens(&elsewhere).await, [false]);
    }

    #[tokio::test]
    async fn no_error_and_no_debug_print_shows_the_token_or_a_signed_link() {
        let server = MockServer::start().await;
        // Nothing listens on a port that was just let go.
        let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let there = format!("http://{}/?signed", gone.local_addr().unwrap());
        drop(gone);
        serves(
            &server,
            &resolve("config.json"),
            ResponseTemplate::new(302).insert_header("location", there.as_str()),
        )
        .await;
        let source = at(&server, Some(TOKEN));
        let e = source.read(COMMIT, &config(b"{}"), 9).await.unwrap_err();
        assert!(matches!(e, SourceError::NoAnswer(_)), "{e:?}");
        let said = format!("{e} {e:?} {source:?}");
        assert!(!said.contains(TOKEN) && !said.contains("signed"), "{said}");
        assert!(said.contains("has_token: true"), "{said}");
        let bad = Hub::new(NAME, Some("two\nlines")).unwrap_err();
        assert!(!format!("{bad} {bad:?}").contains("lines"));
    }

    /// The hub's own words for each refusal, as it answered on 2026-12-22.
    #[tokio::test]
    async fn each_refusal_of_the_hub_is_told_apart() {
        for (status, code, message, expected) in [
            (
                401,
                "",
                "Invalid username or password.",
                SourceError::NoRepository,
            ),
            (404, "RepoNotFound", "", SourceError::NoRepository),
            (
                404,
                "RevisionNotFound",
                "Invalid rev id: nope",
                SourceError::NoRevision,
            ),
            (401, "GatedRepo", "", SourceError::Gated),
            (403, "GatedRepo", "", SourceError::Gated),
        ] {
            let server = MockServer::start().await;
            serves(
                &server,
                &format!("/api/models/{NAME}/revision/main"),
                ResponseTemplate::new(status)
                    .insert_header("x-error-code", code)
                    .insert_header("x-error-message", message),
            )
            .await;
            assert_eq!(
                at(&server, None).commit("main").await,
                Err(expected.clone())
            );
            let with_token = match status {
                401 => SourceError::CredentialRefused,
                _ => expected,
            };
            assert_eq!(
                at(&server, Some(TOKEN)).commit("main").await,
                Err(with_token)
            );
        }
    }

    /// The hub answers a token that it does not know as it answers no token: on
    /// 2026-12-25 it listed a gated repository, and asked for a sign-in at the
    /// first file.
    #[tokio::test]
    async fn a_token_that_the_hub_does_not_know_is_not_a_matter_of_access() {
        let server = MockServer::start().await;
        let closed = ResponseTemplate::new(401)
            .insert_header("x-error-code", "GatedRepo")
            .insert_header(
                "x-error-message",
                "Access to model acme/m is restricted. You must have access to it and be authenticated to access it. Please log in.",
            );
        serves(&server, &resolve("config.json"), closed).await;
        let file = config(b"{}");
        let read = at(&server, Some(TOKEN)).read(COMMIT, &file, 9).await;
        assert_eq!(read, Err(SourceError::CredentialRefused));
        let read = at(&server, None).read(COMMIT, &file, 9).await;
        assert_eq!(read, Err(SourceError::Gated));
    }

    #[tokio::test]
    async fn a_file_that_stays_closed_is_a_matter_of_access() {
        let server = MockServer::start().await;
        serves(&server, &resolve("config.json"), ResponseTemplate::new(403)).await;
        let read = at(&server, Some(TOKEN))
            .read(COMMIT, &config(b"{}"), 9)
            .await;
        assert_eq!(read, Err(SourceError::Gated));
    }

    #[tokio::test]
    async fn a_hub_that_does_not_answer_is_asked_again() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        serves(
            &server,
            &resolve("config.json"),
            ResponseTemplate::new(200).set_body_string("{}"),
        )
        .await;
        let hub = at(&server, None);
        assert_eq!(hub.read(COMMIT, &config(b"{}"), 9).await.unwrap(), b"{}");
        assert_eq!(tokens(&server).await.len(), 3);

        let busy = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&busy)
            .await;
        let e = at(&busy, None).commit("main").await.unwrap_err();
        assert_eq!(e, SourceError::SlowDown("the hub answered 429".into()));
        assert_eq!(tokens(&busy).await.len(), TRIES as usize);
    }

    /// Such as a page of a proxy, with status 200.
    #[tokio::test]
    async fn another_content_than_the_hub_lists_is_asked_for_again() {
        let listed = config(b"{}");
        for wrong in ["<html>busy</html>", "[]", ""] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_string(wrong))
                .up_to_n_times(1)
                .mount(&server)
                .await;
            serves(
                &server,
                &resolve("config.json"),
                ResponseTemplate::new(200).set_body_string("{}"),
            )
            .await;
            let hub = at(&server, None);
            assert_eq!(
                hub.read(COMMIT, &listed, 99).await.unwrap(),
                b"{}",
                "{wrong}"
            );
            assert_eq!(tokens(&server).await.len(), 2, "{wrong}");
        }
        let server = MockServer::start().await;
        serves(
            &server,
            &resolve("config.json"),
            ResponseTemplate::new(200).set_body_string("[]"),
        )
        .await;
        let read = at(&server, None).read(COMMIT, &listed, 99).await;
        assert!(matches!(read, Err(SourceError::NoAnswer(_))), "{read:?}");
        assert_eq!(tokens(&server).await.len(), TRIES as usize);
    }

    #[tokio::test]
    async fn no_more_is_read_than_was_asked_for() {
        let server = MockServer::start().await;
        serves(
            &server,
            &resolve("config.json"),
            ResponseTemplate::new(200).set_body_string("ten bytes."),
        )
        .await;
        let hub = at(&server, None);
        let listed = config(b"ten bytes.");
        assert_eq!(
            hub.read(COMMIT, &listed, 9).await,
            Err(SourceError::TooLarge)
        );
        assert_eq!(hub.read(COMMIT, &listed, 10).await.unwrap().len(), 10);
        // The whole file is no answer to a request for a part of it.
        let e = hub.range(COMMIT, "config.json", 0, 10).await.unwrap_err();
        assert_eq!(e, no_answer("not the part of the file that was asked for"));
    }

    /// An answer that does not say how long it is, and does not end.
    #[tokio::test]
    async fn an_answer_without_an_end_is_not_read_to_it() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let endless = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut asked = [0; 4096];
            let _ = stream.read(&mut asked).await.unwrap();
            let start = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n";
            stream.write_all(start).await.unwrap();
            let mut sent = 0u32;
            while stream.write_all(b"4\r\nmore\r\n").await.is_ok() {
                sent += 1;
            }
            sent
        });
        let hub = Hub::new(NAME, None).unwrap().at(&address);
        let listed = config(b"{}");
        let read = hub.read(COMMIT, &listed, 100);
        let read = tokio::time::timeout(std::time::Duration::from_secs(20), read);
        let other = no_answer("another content than the hub lists for the file");
        assert_eq!(read.await.unwrap(), Err(other));
        // Tenir hung up.
        assert!(endless.await.unwrap() > 0);
    }

    #[tokio::test]
    async fn a_part_of_a_file_is_asked_for_by_its_bytes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(resolve("w")))
            .and(header("range", "bytes=8-10"))
            .respond_with(
                ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 8-10/99")
                    .set_body_string("abc"),
            )
            .mount(&server)
            .await;
        let part = at(&server, None).range(COMMIT, "w", 8, 3).await.unwrap();
        assert_eq!(part, b"abc");
    }

    #[test]
    fn a_name_that_is_no_model_is_refused() {
        for name in [
            "", "gpt2", "a/", "/b", "a/b/c", "../x", "a/..", "a/b?c", "a b/c",
        ] {
            let e = Hub::new(name, None).unwrap_err();
            assert_eq!(e, NotUsable::Name(shown(name)), "{name}");
        }
        assert_eq!(
            Hub::new("gpt2", None).unwrap_err().to_string(),
            "`gpt2` is not the full name of a model on Hugging Face; write the model's full name, as `owner/model`, from its page"
        );
    }
}
