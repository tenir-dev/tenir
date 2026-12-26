// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"flag"
	"fmt"
	"os"
	"strings"
	"time"
)

// closed waits until nothing can be reached from this pod, so that what
// starts after it finds the network closed from its first moment. It fails
// when something still can after the time it is given: then no network policy
// holds this pod.
func closed(args []string) {
	flags := flag.NewFlagSet("closed", flag.ExitOnError)
	within := flags.Duration("within", 20*time.Second, "how long it may take to close")
	_ = flags.Parse(args)
	began, reached := time.Now(), 0
	for time.Since(began) < *within {
		open := ""
		for _, target := range flags.Args() {
			if quick(target) == nil {
				open = target
				break
			}
		}
		if open == "" {
			fmt.Printf("closed after %s, %d tries got out\n", time.Since(began).Round(time.Millisecond), reached)
			return
		}
		reached++
		time.Sleep(50 * time.Millisecond)
	}
	fmt.Printf("still open after %s: %s\n", *within, strings.Join(flags.Args(), " "))
	os.Exit(1)
}
