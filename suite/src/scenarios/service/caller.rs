// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A pod that calls services by plain HTTP, from wherever a scenario puts it
//! and with whatever labels it gives it.

use std::time::Duration;

use anyhow::{Context, ensure};

use super::super::model::APPLY;
use super::super::model::caller::pod_with_curl;
use crate::cluster::Cluster;

/// What one request came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Got {
    /// Curl's exit code.
    pub code: i32,
    /// The status, and 0 where nobody answered.
    pub status: u16,
    /// The version and the copy of the shop that answered.
    pub version: String,
    pub copy: String,
    /// The answer, or what curl complained of.
    pub text: String,
}

impl Got {
    /// Reads what [`ASK`] printed.
    fn of(printed: &str) -> anyhow::Result<Self> {
        let (first, text) = printed.split_once('\n').unwrap_or((printed, ""));
        let mut words = first.split_whitespace();
        let mut number = |what: &str| {
            let word = words.next().unwrap_or_default();
            let number = word.parse::<u16>();
            number.with_context(|| format!("{word:?} is not {what}: {printed:?}"))
        };
        let (code, status) = (number("curl's exit code")?, number("a status")?);
        let mut word = || words.next().unwrap_or_default().to_owned();
        Ok(Self {
            code: i32::from(code),
            status,
            version: word(),
            copy: word(),
            text: text.trim().to_owned(),
        })
    }

    pub fn told(&self) -> String {
        if self.status == 0 {
            format!("no answer (curl {}: {})", self.code, self.text)
        } else {
            format!("{} from {:?}: {}", self.status, self.copy, self.text)
        }
    }
}

/// Asks `$1` once, for five seconds at the most.
const ASK: &str = r#"rm -f /tmp/body
said=$(curl --silent --show-error --max-time 5 -o /tmp/body \
  -w '%{http_code} %header{shop-version} %header{shop-copy}' "$1" 2> /tmp/error)
echo "$? $said"
cat /tmp/error
cat /tmp/body 2> /dev/null || true
"#;

pub struct Caller<'a> {
    cluster: &'a Cluster,
    pub namespace: String,
    pub name: String,
}

impl<'a> Caller<'a> {
    /// A pod of this name with curl in it and these labels, once it runs.
    pub fn start(
        cluster: &'a Cluster,
        namespace: &str,
        name: &str,
        labels: &[(&str, &str)],
    ) -> anyhow::Result<Self> {
        let mut pod = pod_with_curl(namespace, "default", name);
        for (label, value) in labels {
            pod["metadata"]["labels"][*label] = (*value).into();
        }
        cluster.kubectl_with(&APPLY, Some(pod.to_string().as_bytes()))?;
        cluster.kubectl(&[
            "-n",
            namespace,
            "wait",
            "--for=condition=Ready",
            &format!("pod/{name}"),
            "--timeout=3m",
        ])?;
        Ok(Self {
            cluster,
            namespace: namespace.to_owned(),
            name: name.to_owned(),
        })
    }

    pub fn who(&self) -> String {
        format!("{}/{}", self.namespace, self.name)
    }

    /// What a script prints that the pod's shell runs.
    pub fn sh(&self, script: &str, arguments: &[&str]) -> anyhow::Result<String> {
        let exec = ["-n", &self.namespace, "exec", &self.name, "--"];
        let args = [&exec[..], &["sh", "-c", script, "caller"], arguments].concat();
        self.cluster.kubectl_within(&args, Duration::from_secs(60))
    }

    pub fn get(&self, url: &str) -> anyhow::Result<Got> {
        Got::of(&self.sh(ASK, &[url])?)
    }

    /// Nobody answers it at `url`, in none of three tries.
    pub fn gets_none(&self, url: &str) -> anyhow::Result<String> {
        let mut last = String::new();
        for _ in 0..3 {
            let got = self.get(url)?;
            ensure!(
                got.status == 0 && got.code != 0,
                "{} is to get no answer at {url}, and got {}",
                self.who(),
                got.told()
            );
            last = got.told();
        }
        Ok(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_read_with_the_copy_that_gave_it() {
        let got = Got::of("0 200 1.0 checkout-a49e-x\n{\"goods\":[]}\n").unwrap();
        assert_eq!((got.code, got.status), (0, 200));
        assert_eq!(got.copy, "checkout-a49e-x");
        assert_eq!(got.text, "{\"goods\":[]}");
    }

    #[test]
    fn nobody_answers_without_a_status() {
        let got = Got::of("28 000  \ncurl: (28) Connection timed out\n").unwrap();
        assert_eq!((got.code, got.status), (28, 0));
        assert!(got.told().starts_with("no answer (curl 28: "));
        assert!(Got::of("").is_err());
    }
}
