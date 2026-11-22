// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What an image reference says about the version that runs.

/// The tag of an image reference, or its digest when it has no tag, as in
/// `ghcr.io/agent-substrate/substrate/ateapi:v1.0.0` or `repo@sha256:…`.
pub fn version(reference: &str) -> Option<String> {
    let (name, digest) = match reference.split_once('@') {
        Some((name, digest)) => (name, Some(digest)),
        None => (reference, None),
    };
    let last = name.rsplit('/').next().unwrap_or(name);
    match last.split_once(':') {
        Some((_, tag)) if !tag.is_empty() => Some(tag.to_owned()),
        _ => digest.map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::version;

    #[test]
    fn takes_the_tag_then_the_digest() {
        assert_eq!(
            version("ghcr.io/agent-substrate/substrate/ateapi:v1.0.0").as_deref(),
            Some("v1.0.0")
        );
        assert_eq!(
            version("localhost:5001/ax-server:e2e").as_deref(),
            Some("e2e")
        );
        assert_eq!(
            version("registry.k8s.io/pause:3.10@sha256:abc").as_deref(),
            Some("3.10")
        );
        assert_eq!(
            version("ghcr.io/acme/agent@sha256:0123").as_deref(),
            Some("sha256:0123")
        );
        assert_eq!(
            version("localhost:5001/agent"),
            None,
            "a registry port is not a tag"
        );
        assert_eq!(version("busybox"), None);
    }
}
