// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"context"
	"fmt"
	"net"
	"strings"
	"time"
)

// reach tries to open a connection to each address, and says for each what
// came of it. A name is looked up first, and "name:" alone is only looked up.
func reach(targets []string) {
	for _, target := range targets {
		began := time.Now()
		err := open(target)
		took := time.Since(began).Round(time.Millisecond)
		if err == nil {
			fmt.Printf("REACH %s yes (%s)\n", target, took)
		} else {
			fmt.Printf("REACH %s no (%s, %s)\n", target, took, strings.ReplaceAll(err.Error(), "\n", " "))
		}
	}
}

func open(target string) error { return openWithin(target, 5*time.Second) }

func quick(target string) error { return openWithin(target, time.Second) }

func openWithin(target string, limit time.Duration) error {
	ctx, cancel := context.WithTimeout(context.Background(), limit)
	defer cancel()
	if name, lookup := strings.CutSuffix(target, ":"); lookup {
		_, err := net.DefaultResolver.LookupHost(ctx, name)
		return err
	}
	connection, err := (&net.Dialer{}).DialContext(ctx, "tcp", target)
	if err == nil {
		connection.Close()
	}
	return err
}
