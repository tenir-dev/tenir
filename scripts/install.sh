#!/bin/sh
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Installs the tenir command line from a release:
#
#     curl -fsSL https://dl.tenir.dev/install.sh | bash
#
# It runs on Linux on amd64 or arm64 and on macOS on arm64, and refuses any
# other machine. It downloads the release's archive for this machine and the
# release's SHA256SUMS, checks the archive against them, and installs `tenir`
# into /usr/local/bin when you may write there, or into ~/.local/bin. It asks
# nothing, so it runs the same piped, in a terminal or in CI, and it needs no
# GitHub sign-in.
#
# What it reads from the environment:
#
#     TENIR_VERSION        the release to install, such as 0.6.2; the newest
#                          when unset, as named by the file `latest`
#     TENIR_INSTALL_DIR    where to install, instead of the choice above
#     TENIR_DOWNLOAD_URL   where the releases are, https://dl.tenir.dev by
#                          default; tests point it at a server of their own
#     TENIR_INSTALL_OS     for tests: stand in for `uname -s` and `uname -m`
#     TENIR_INSTALL_ARCH
#
# The store holds, for each release, v<version>/ with the three archives,
# SHA256SUMS and this script, and at its root the newest release's script
# and `latest`, which holds that release's version.
#
# The whole script is one function, called on its last line, so a download
# cut short runs nothing.
set -eu

tenir_install() {
	base="${TENIR_DOWNLOAD_URL:-https://dl.tenir.dev}"
	base="${base%/}"
	staged=""
	tmp=""

	case "${1:-}" in
	"") ;;
	-h | --help)
		usage
		return 0
		;;
	*) fail "takes no arguments: set TENIR_VERSION or TENIR_INSTALL_DIR instead of $1" ;;
	esac

	# The machine, and the release's name for it.
	os="${TENIR_INSTALL_OS:-$(uname -s)}"
	arch="${TENIR_INSTALL_ARCH:-$(uname -m)}"
	# A shell under Rosetta on an Apple silicon Mac says x86_64.
	if [ -z "${TENIR_INSTALL_ARCH:-}" ] && [ "${os}" = Darwin ] && [ "${arch}" = x86_64 ] &&
		[ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
		arch=arm64
	fi
	case "${os}/${arch}" in
	Linux/x86_64 | Linux/amd64) platform=linux-amd64 ;;
	Linux/aarch64 | Linux/arm64) platform=linux-arm64 ;;
	Darwin/arm64 | Darwin/aarch64) platform=darwin-arm64 ;;
	*) fail "this machine is ${os} on ${arch}, and Tenir's releases are for Linux on amd64, Linux on arm64 and macOS on arm64 only. Nothing was installed." ;;
	esac

	command -v curl >/dev/null 2>&1 || fail "curl is needed to download Tenir. Nothing was installed."
	command -v tar >/dev/null 2>&1 || fail "tar is needed to unpack Tenir. Nothing was installed."
	sha256 /dev/null >/dev/null 2>&1 ||
		fail "sha256sum, shasum or openssl is needed to check the download. Nothing was installed."

	tmp="$(mktemp -d 2>/dev/null || mktemp -d -t tenir-install)"
	trap 'cleanup' EXIT
	trap 'cleanup; exit 130' INT
	trap 'cleanup; exit 143' TERM

	# The release: the one asked for, or the newest.
	if [ -n "${TENIR_VERSION:-}" ]; then
		version="${TENIR_VERSION#v}"
	else
		fetch "${base}/latest" "${tmp}/latest" ||
			fail "could not read the newest release's version from ${base}/latest. Nothing was installed."
		version="$(sed -n '1{s/[[:space:]]*$//;s/^v//;p;}' "${tmp}/latest")"
	fi
	case "${version}" in
	*[!0-9A-Za-z.+-]*) fail "\"${version}\" is not a release's version, such as 0.6.2. Nothing was installed." ;;
	[0-9]*.[0-9]*.[0-9]*) ;;
	*) fail "\"${version}\" is not a release's version, such as 0.6.2. Nothing was installed." ;;
	esac

	archive="tenir-${version}-${platform}.tar.gz"
	release="${base}/v${version}"
	say "Tenir ${version} for ${platform}, from ${release}/"
	fetch "${release}/${archive}" "${tmp}/${archive}" ||
		fail "could not download ${release}/${archive}. Nothing was installed."
	fetch "${release}/SHA256SUMS" "${tmp}/SHA256SUMS" ||
		fail "could not download ${release}/SHA256SUMS. Nothing was installed."

	# The archive must match its line in SHA256SUMS, or nothing is installed.
	expected="$(awk -v name="${archive}" '$2 == name || $2 == "*" name { print $1 }' "${tmp}/SHA256SUMS" | tr 'A-F' 'a-f')"
	case "${expected}" in
	"") fail "SHA256SUMS of Tenir ${version} has no line for ${archive}. Nothing was installed." ;;
	*[!0-9a-f]*) fail "SHA256SUMS of Tenir ${version} has more than one line, or no SHA-256, for ${archive}. Nothing was installed." ;;
	esac
	[ "${#expected}" -eq 64 ] ||
		fail "SHA256SUMS of Tenir ${version} has no SHA-256 for ${archive}. Nothing was installed."
	actual="$(sha256 "${tmp}/${archive}")"
	[ "${actual}" = "${expected}" ] ||
		fail "the download of ${archive} does not match SHA256SUMS: its SHA-256 is ${actual:-unknown}, and SHA256SUMS says ${expected}. Nothing was installed."
	say "Checked ${archive} against SHA256SUMS."

	mkdir "${tmp}/unpacked"
	tar -xzf "${tmp}/${archive}" -C "${tmp}/unpacked" tenir ||
		fail "could not unpack tenir from ${archive}. Nothing was installed."
	new="${tmp}/unpacked/tenir"
	if [ ! -f "${new}" ] || [ -L "${new}" ]; then
		fail "${archive} holds no tenir file. Nothing was installed."
	fi
	chmod 0755 "${new}"
	# A binary that does not run here, or that is another version, is not
	# installed.
	said="$("${new}" --version 2>&1)" ||
		fail "the tenir of ${archive} does not run on this machine: ${said}. Nothing was installed."
	[ "${said}" = "tenir ${version}" ] ||
		fail "the tenir of ${archive} says \"${said}\", not \"tenir ${version}\". Nothing was installed."

	# Where it goes: /usr/local/bin when it may be written, or ~/.local/bin.
	if [ -n "${TENIR_INSTALL_DIR:-}" ]; then
		dir="${TENIR_INSTALL_DIR%/}"
	elif [ -d /usr/local/bin ] && [ -w /usr/local/bin ]; then
		dir=/usr/local/bin
	elif [ -n "${HOME:-}" ]; then
		dir="${HOME}/.local/bin"
	else
		fail "HOME is not set and /usr/local/bin cannot be written: set TENIR_INSTALL_DIR. Nothing was installed."
	fi
	mkdir -p "${dir}" 2>/dev/null || fail "could not create ${dir}. Nothing was installed."
	# Copied beside its place, then renamed over it, so that a tenir that
	# runs is never half written.
	staged="${dir}/.tenir.install.$$"
	if ! cp "${new}" "${staged}" 2>/dev/null || ! chmod 0755 "${staged}"; then
		fail "could not write to ${dir}: set TENIR_INSTALL_DIR to a directory you may write. Nothing was installed."
	fi
	mv -f "${staged}" "${dir}/tenir" || fail "could not install ${dir}/tenir. Nothing was installed."
	staged=""
	say "Installed ${said} at ${dir}/tenir."

	# The line to run next.
	run=tenir
	case ":${PATH:-}:" in
	*":${dir}:"*)
		found="$(command -v tenir 2>/dev/null || true)"
		if [ -n "${found}" ] && [ "${found}" != "${dir}/tenir" ]; then
			say "Another tenir comes first on your PATH, at ${found}. Remove it, or run ${dir}/tenir."
			run="${dir}/tenir"
		fi
		;;
	*)
		say "${dir} is not on your PATH. Add it, in your shell's profile too:"
		say "  export PATH=\"${dir}:\$PATH\""
		run="${dir}/tenir"
		;;
	esac
	# Releases before `tenir onboard` start from the quickstart.
	if "${dir}/tenir" onboard --help >/dev/null 2>&1; then
		say "Next: ${run} onboard"
	else
		say "Next: the quickstart of Tenir ${version}, https://github.com/tenir-dev/tenir/blob/v${version}/docs/quickstart.md"
	fi
}

usage() {
	say "Installs the tenir command line from a release, and asks nothing:"
	say ""
	say "  curl -fsSL https://dl.tenir.dev/install.sh | bash"
	say ""
	say "  TENIR_VERSION       the release to install, such as 0.6.2; the newest when unset"
	say "  TENIR_INSTALL_DIR   where to install; /usr/local/bin when you may write there,"
	say "                      or ~/.local/bin"
	say "  TENIR_DOWNLOAD_URL  where the releases are, https://dl.tenir.dev by default"
}

say() {
	printf '%s\n' "$*"
}

fail() {
	printf 'tenir install: %s\n' "$*" >&2
	exit 1
}

cleanup() {
	if [ -n "${staged:-}" ]; then rm -f "${staged}"; fi
	if [ -n "${tmp:-}" ]; then rm -rf "${tmp}"; fi
}

# Downloads $1 to $2. Over HTTPS, a redirect may not leave HTTPS.
fetch() {
	case "$1" in
	https://*) curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
		--retry 3 --connect-timeout 20 --output "$2" "$1" ;;
	*) curl --fail --silent --show-error --location --retry 3 --connect-timeout 20 --output "$2" "$1" ;;
	esac
}

# Prints the SHA-256 of a file, in lowercase hex.
sha256() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | awk '{ print $1 }'
	elif command -v shasum >/dev/null 2>&1; then
		shasum -a 256 "$1" | awk '{ print $1 }'
	elif command -v openssl >/dev/null 2>&1; then
		openssl dgst -sha256 -r "$1" | awk '{ print $1 }'
	else
		return 1
	fi
}

tenir_install "$@"
