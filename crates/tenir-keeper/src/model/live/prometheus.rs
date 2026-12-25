// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! One question to Prometheus, and its answer.
//!
//! Tenir asks for the samples as they were scraped, and counts itself what a
//! counter rose by. Prometheus' own `increase` stretches a rise to the ends of
//! the time it is asked about, each series by its own measure, so two edges of
//! one histogram no longer fit each other, and it leaves out the first calls of
//! a series that is new.

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::{StatusCode, Url};
use serde::Deserialize;
use tenir_record::values::Timestamp;

use super::{Blind, Why};
use crate::draft::shown;

/// How long one question may take, its answer included.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// The most of one answer. An hour of a model with three classes is 2 MB
/// when Prometheus scrapes every 15 seconds.
const BYTES_MAX: usize = 32 << 20;

/// One value of a series, and when it was scraped, in thousandths of a second
/// since 1970.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub at: i64,
    pub value: f64,
}

/// One series: its labels, with its name as `__name__`, and its samples from
/// the oldest.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Series {
    pub labels: BTreeMap<String, String>,
    pub samples: Vec<Sample>,
}

impl Series {
    /// A label, or nothing in its place, as Prometheus reads one that is not
    /// there.
    pub fn label(&self, name: &str) -> &str {
        self.labels.get(name).map_or("", String::as_str)
    }

    pub fn name(&self) -> &str {
        self.label("__name__")
    }
}

/// The Prometheus that has the models' numbers.
#[derive(Debug, Clone)]
pub struct Prometheus {
    client: reqwest::Client,
    address: String,
}

impl Prometheus {
    /// The one at `address`, without a slash at its end.
    pub fn at(address: &str) -> Result<Self, Why> {
        let no_client = |why: &str, detail: String| Why::NoAnswer {
            address: address.to_owned(),
            why: why.to_owned(),
            detail,
        };
        tenir_cluster::tls();
        let mut client = reqwest::Client::builder()
            .user_agent("tenir")
            .redirect(reqwest::redirect::Policy::none())
            .timeout(ANSWER_WITHIN);
        // A proxy that the cluster gives its pods knows no Service.
        let host =
            Url::parse(address).map_err(|e| no_client("that is no address", e.to_string()))?;
        let host = host.host_str().unwrap_or_default();
        if host.split('.').skip(1).any(|part| part == "svc") {
            client = client.no_proxy();
        }
        Ok(Self {
            client: client
                .build()
                .map_err(|e| no_client("Tenir cannot ask it", chain(&e.without_url())))?,
            address: address.to_owned(),
        })
    }

    /// What `look` finds, or that it took too long. A question has its own
    /// limit, and several of them one more.
    pub(super) async fn in_time<T>(
        &self,
        within: Duration,
        look: impl Future<Output = Result<T, Blind>>,
    ) -> Result<T, Blind> {
        tokio::time::timeout(within, look)
            .await
            .unwrap_or_else(|_| {
                Err(Blind::from(Why::NoAnswer {
                    address: self.address.clone(),
                    why: format!("not all of it came within {} seconds", within.as_secs()),
                    detail: String::new(),
                }))
            })
    }

    /// What time it is for Prometheus. The samples have its time and not the
    /// keeper's.
    pub(super) async fn now(&self) -> Result<Timestamp, Why> {
        match self.answer("time()", None).await? {
            Answer::Scalar((at, _)) => {
                let now = jiff::Timestamp::from_millisecond(millis(at));
                now.map(Timestamp::from_jiff)
                    .map_err(|_| Why::NoSense(format!("the time {at}")))
            }
            _ => Err(Why::NoSense("no time to the question `time()`".into())),
        }
    }

    /// The series that `query` selects, as they are at `at`.
    pub(super) async fn ask(&self, query: &str, at: &Timestamp) -> Result<Vec<Series>, Why> {
        self.answer(query, Some(at)).await?.series()
    }

    async fn answer(&self, query: &str, at: Option<&Timestamp>) -> Result<Answer, Why> {
        let no_answer = |e: reqwest::Error| Why::NoAnswer {
            address: self.address.clone(),
            why: broke(&e),
            detail: chain(&e.without_url()),
        };
        let mut url = Url::parse(&format!("{}/api/v1/query", self.address))
            .map_err(|e| Why::NoSense(e.to_string()))?;
        url.query_pairs_mut().append_pair("query", query);
        if let Some(at) = at {
            url.query_pairs_mut()
                .append_pair("time", &at.as_jiff().to_string());
        }
        let mut answer = self.client.get(url).send().await.map_err(no_answer)?;
        let status = answer.status();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(Why::LetsNobodyIn {
                address: self.address.clone(),
                status: status.as_u16(),
            });
        }
        let mut body = Vec::new();
        while let Some(part) = answer.chunk().await.map_err(no_answer)? {
            if body.len() + part.len() > BYTES_MAX {
                return Err(Why::NoSense(format!(
                    "an answer of more than {BYTES_MAX} bytes"
                )));
            }
            body.extend_from_slice(&part);
        }
        read(&body).map_err(|why| match why {
            // An error page of whatever stands in front of it.
            Why::NoSense(_) if !status.is_success() => Why::NoAnswer {
                address: self.address.clone(),
                why: format!("HTTP {}", status.as_u16()),
                detail: String::new(),
            },
            why => why,
        })
    }
}

/// Why no answer came, in words for whoever reads the status.
fn broke(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return format!("none came within {} seconds", ANSWER_WITHIN.as_secs());
    }
    let mut cause = std::error::Error::source(error);
    while let Some(e) = cause {
        let kind = e.downcast_ref::<std::io::Error>().map(std::io::Error::kind);
        if kind == Some(std::io::ErrorKind::ConnectionRefused) {
            return "it refused the connection".to_owned();
        }
        // The library has no kind for it, and says so first.
        if e.to_string().starts_with("dns error") {
            return "its name is not known".to_owned();
        }
        cause = e.source();
    }
    if error.is_connect() {
        "no connection to it came about".to_owned()
    } else {
        "the connection broke off".to_owned()
    }
}

/// An error with what caused it: reqwest's own says only that a request was
/// not sent.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(e) = cause {
        text = format!("{text}: {e}");
        cause = e.source();
    }
    shown(&text)
}

#[derive(Deserialize)]
struct Body {
    status: String,
    #[serde(default)]
    data: Option<Answer>,
    #[serde(default)]
    error: String,
    /// Of what the answer lacks. Prometheus has none for a plain question; one
    /// that asks other stores says here which it did not reach.
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "resultType", content = "result", rename_all = "lowercase")]
enum Answer {
    Matrix(Vec<Of>),
    Vector(Vec<Of>),
    Scalar((f64, String)),
}

#[derive(Deserialize)]
struct Of {
    metric: BTreeMap<String, String>,
    #[serde(default)]
    values: Vec<(f64, String)>,
    #[serde(default)]
    value: Option<(f64, String)>,
}

fn read(body: &[u8]) -> Result<Answer, Why> {
    let body: Body = serde_json::from_slice(body)
        .map_err(|_| Why::NoSense("no answer of a Prometheus".into()))?;
    if body.status != "success" {
        return Err(Why::Error(shown(&body.error)));
    }
    if let Some(warning) = body.warnings.first() {
        return Err(Why::InPart(shown(warning)));
    }
    body.data
        .ok_or_else(|| Why::NoSense("an answer without data".into()))
}

#[cfg(test)]
pub(super) fn series_of(body: &[u8]) -> Result<Vec<Series>, Why> {
    read(body)?.series()
}

impl Answer {
    fn series(self) -> Result<Vec<Series>, Why> {
        let (Self::Matrix(all) | Self::Vector(all)) = self else {
            return Err(Why::NoSense("an answer that is no list of series".into()));
        };
        all.into_iter()
            .map(|one| {
                let samples = one.values.into_iter().chain(one.value);
                let samples = samples
                    .map(|(at, value)| {
                        Some(Sample {
                            at: millis(at),
                            value: value.parse().ok()?,
                        })
                    })
                    .collect::<Option<Vec<_>>>();
                Ok(Series {
                    samples: samples
                        .ok_or_else(|| Why::NoSense("a sample that is no number".into()))?,
                    labels: one.metric,
                })
            })
            .collect()
    }
}

#[allow(clippy::cast_possible_truncation)]
fn millis(seconds: f64) -> i64 {
    (seconds * 1000.0).round() as i64
}
