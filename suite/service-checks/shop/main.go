// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// shop is what the checks of services run: a service whose faults are chosen
// by its environment, a caller that sends at a fixed rate and writes down
// every answer, and a driver that tries an image which runs beside it.
package main

import (
	"fmt"
	"os"
)

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: shop serve|load|drive|reach|closed|eager")
		os.Exit(2)
	}
	switch os.Args[1] {
	case "serve":
		serve()
	case "load":
		load(os.Args[2:])
	case "drive":
		drive(os.Args[2:])
	case "reach":
		reach(os.Args[2:])
	case "closed":
		closed(os.Args[2:])
	case "eager":
		reach(os.Args[2:])
		serve()
	default:
		fmt.Fprintln(os.Stderr, "unknown command", os.Args[1])
		os.Exit(2)
	}
}
