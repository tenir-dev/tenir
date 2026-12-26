// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"runtime"
	"time"
)

// touched is that much memory in use. Memory that nothing has written to
// counts against no limit.
func touched(mib int) []byte {
	held := make([]byte, mib<<20)
	for i := 0; i < len(held); i += 4096 {
		held[i] = 1
	}
	return held
}

// eatMemory takes 16 MiB more every 50 milliseconds, so that a look at the
// copy's memory can see it grow, and ends with the process.
func eatMemory() {
	var eaten [][]byte
	for {
		eaten = append(eaten, touched(16))
		time.Sleep(50 * time.Millisecond)
	}
}

// burn uses that much CPU time, and not that much time: when many answers
// share the copy's CPU, each takes longer, as real work does.
func burn(cost time.Duration) {
	if cost <= 0 {
		return
	}
	// The clock is the thread's, so the goroutine stays on it.
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	for began := cpuTime(); cpuTime()-began < cost; {
		spin()
	}
}

// spin is a few microseconds of work, kept out of line so that the compiler
// does not drop it.
//
//go:noinline
func spin() uint64 {
	n := uint64(1)
	for range 20_000 {
		n = n*6364136223846793005 + 1442695040888963407
	}
	return n
}
