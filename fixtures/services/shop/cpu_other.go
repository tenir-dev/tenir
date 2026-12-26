// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//go:build !linux

package main

import "time"

var began = time.Now()

// cpuTime is the time that has passed: only Linux, where the image runs,
// counts a thread's CPU time in a way that Go's standard library reads.
func cpuTime() time.Duration {
	return time.Since(began)
}
