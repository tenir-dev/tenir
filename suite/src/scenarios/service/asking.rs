// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A caller that asks services all the time, and what became of each of its
//! requests.
//!
//! The shells that ask run in the caller's own pod, so none of them waits for
//! this process or for the keeper's. Each writes a line into a journal when it
//! sends a request and one when that ended: a request that never ends shows
//! too, as one that was sent. Every request opens a connection of its own.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, bail, ensure};

use super::caller::Caller;

/// Asks each of the pairs of a name and an address that follow, one request
/// after another. The braces around `asker` let the `kubectl exec` that starts
/// it end: a shell that redirects a function keeps the output that it had open.
const ASK: &str = r#"mkdir -p /tmp/asks && cd /tmp/asks || exit 1
asker() {
  n=0
  while [ ! -e stop ]; do
    n=$((n + 1)); id="$1.$n"
    rm -f "$1.body"
    read -r now _ < /proc/uptime
    echo "> $id $now" >> journal
    said=$(curl --silent --show-error --max-time 10 -o "$1.body" \
      -w '%{http_code} %header{shop-copy}' "$2" 2> "$1.error")
    code=$?
    read -r now _ < /proc/uptime
    echo "< $id $now $code $said" >> journal
    case "$code $said" in
      "0 200 "*) ;;
      *) echo "! $id $(cat "$1.error" "$1.body" 2> /dev/null | tr '\n' ' ' | cut -c 1-300)" >> journal ;;
    esac
    sleep 0.5
  done
}
while [ "$#" -gt 1 ]; do
  { asker "$1" "$2"; } < /dev/null > /dev/null 2>&1 &
  shift 2
done
"#;

/// The pod's uptime, and then the journal.
const READ: &str = "read -r now _ < /proc/uptime; echo \"$now\"; cat /tmp/asks/journal";

/// What became of the requests to one address.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tally {
    pub answered: usize,
    /// Each request that had no whole 200, with what the caller has of it.
    pub lost: Vec<String>,
    /// The seconds between two answers' ends, at the most, the time since the
    /// last one among them.
    pub gap: f64,
    /// The copies that answered.
    pub copies: BTreeSet<String>,
}

impl Tally {
    pub fn told(&self) -> String {
        format!(
            "{} answered and {} lost, by {} copies, with {:.1} s between two answers at the most",
            self.answered,
            self.lost.len(),
            self.copies.len(),
            self.gap
        )
    }
}

/// When a request without an end counts as lost: curl gives up after 10 s.
const NEVER: f64 = 15.0;

/// Shells in a pod that ask.
pub struct Asking<'a> {
    caller: &'a Caller<'a>,
}

impl<'a> Asking<'a> {
    /// Begins to ask at each address, which has a name of one word.
    pub fn start(caller: &'a Caller<'a>, whom: &[(&str, &str)]) -> anyhow::Result<Self> {
        let whom: Vec<&str> = whom.iter().flat_map(|(name, url)| [*name, *url]).collect();
        caller.sh(ASK, &whom)?;
        Ok(Self { caller })
    }

    /// What became of every request so far, by the name of the address, and
    /// the journal itself.
    pub fn look(&self) -> anyhow::Result<(BTreeMap<String, Tally>, String)> {
        let printed = self.caller.sh(READ, &[])?;
        Ok((tally(&printed)?, printed))
    }

    pub fn stop(&self) -> anyhow::Result<()> {
        self.caller.sh("touch /tmp/asks/stop", &[]).map(drop)
    }
}

fn tally(printed: &str) -> anyhow::Result<BTreeMap<String, Tally>> {
    let (now, journal) = printed.split_once('\n').context("no uptime")?;
    let now: f64 = now.trim().parse().with_context(|| format!("{now:?}"))?;
    let mut all: BTreeMap<String, Tally> = BTreeMap::new();
    let mut open: BTreeMap<&str, f64> = BTreeMap::new();
    let mut last: BTreeMap<String, f64> = BTreeMap::new();
    let mut why: BTreeMap<&str, &str> = BTreeMap::new();
    let mut lost: Vec<(&str, String)> = Vec::new();
    // A line that is still being written is left out.
    let whole = journal.rfind('\n').map_or(0, |end| end + 1);
    for line in journal[..whole].lines() {
        let mut words = line.splitn(3, ' ');
        let (Some(what), Some(id), Some(rest)) = (words.next(), words.next(), words.next()) else {
            bail!("the journal has {line:?}");
        };
        let name = id.rsplit_once('.').map_or(id, |(name, _)| name);
        let of = all.entry(name.to_owned()).or_default();
        let mut words = rest.split_whitespace();
        let mut word = || words.next().unwrap_or_default();
        match what {
            ">" => {
                let at = word().parse()?;
                last.entry(name.to_owned()).or_insert(at);
                open.insert(id, at);
            }
            "<" => {
                ensure!(open.remove(id).is_some(), "{id} ended and was never sent");
                let at: f64 = word().parse()?;
                let (code, status, copy) = (word(), word(), word());
                if (code, status) == ("0", "200") {
                    of.answered += 1;
                    of.copies.insert(copy.to_owned());
                    if let Some(before) = last.insert(name.to_owned(), at) {
                        of.gap = of.gap.max(at - before);
                    }
                } else {
                    lost.push((id, format!("{id}: curl {code}, status {status}")));
                }
            }
            "!" => drop(why.insert(id, rest)),
            _ => bail!("the journal has {line:?}"),
        }
    }
    for (id, at) in open {
        if now - at > NEVER {
            lost.push((id, format!("{id}: it never ended")));
        }
    }
    for (id, line) in lost {
        let name = id.rsplit_once('.').map_or(id, |(name, _)| name);
        let why = why.get(id).map(|why| format!(": {why}"));
        let of = all.entry(name.to_owned()).or_default();
        of.lost.push(line + &why.unwrap_or_default());
    }
    for (name, of) in &mut all {
        if let Some(at) = last.get(name) {
            of.gap = of.gap.max(now - at);
        }
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_request_is_counted_once_and_one_without_an_end_is_lost() {
        let all = tally(
            "40.0\n> checkout.1 1.0\n< checkout.1 1.5 0 200 checkout-a\n> cart.1 1.0\n\
             > checkout.2 2.0\n< checkout.2 9.5 0 200 checkout-b\n\
             > checkout.3 10.0\n< checkout.3 10.1 0 502 checkout-b\n! checkout.3 the bank is away\n\
             > checkout.4 39.0\n< checkout.4 39.5 0 200 checkout-b\n> checkout.5 39.9",
        )
        .unwrap();
        let checkout = &all["checkout"];
        assert_eq!((checkout.answered, checkout.copies.len()), (3, 2));
        assert_eq!(
            checkout.lost,
            ["checkout.3: curl 0, status 502: the bank is away"]
        );
        assert!((checkout.gap - 30.0).abs() < 0.01, "{}", checkout.gap);
        assert_eq!(all["cart"].lost, ["cart.1: it never ended"]);
        assert!((all["cart"].gap - 39.0).abs() < 0.01);
    }

    #[test]
    fn an_answer_that_nobody_gave_is_lost() {
        let all = tally("5.0\n> a.1 1.0\n< a.1 2.0 7 000\n! a.1 refused\n").unwrap();
        assert_eq!(all["a"].lost, ["a.1: curl 7, status 000: refused"]);
        assert_eq!(all["a"].answered, 0);
    }
}
