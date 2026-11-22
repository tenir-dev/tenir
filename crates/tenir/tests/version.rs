// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

use std::process::Command;

#[test]
fn prints_its_version() {
    for args in [&[][..], &["--version"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_tenir"))
            .args(args)
            .output()
            .expect("run tenir");
        assert!(out.status.success(), "tenir {args:?} failed");
        let stdout = String::from_utf8(out.stdout).expect("utf-8 output");
        assert_eq!(
            stdout.trim(),
            format!("tenir {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
