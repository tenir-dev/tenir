// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! `tenir decide <id> <option>`: answers a decision under `decisions/` in
//! the caller's name, in a pull request of theirs. The charter lets only
//! the crew that owns the decision answer it, once, and the gate holds to
//! the same.

use std::process::ExitCode;

use tenir_api::said::Said;
use tenir_record::values::Timestamp;

use super::on::On;

#[derive(Debug, clap::Args)]
pub struct Decide {
    /// The decision, as its file's name under decisions/.
    pub id: String,
    /// The option to take.
    pub option: String,
    #[command(flatten)]
    pub on: On,
}

pub fn run(args: &Decide) -> anyhow::Result<ExitCode> {
    let session = args.on.session()?;
    let record = session.record()?;
    let change = tenir_api::actions::decide(
        &record,
        &session.login,
        &args.id,
        &args.option,
        Timestamp::now(),
    )?;
    let said = Said::decide(&record, &args.id, &args.option);
    println!("{}", session.open(change, &said)?);
    Ok(ExitCode::SUCCESS)
}
