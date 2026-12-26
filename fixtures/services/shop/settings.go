// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"fmt"
	"net/url"
	"strconv"
	"strings"
	"time"
)

const (
	checkout = "checkout"
	cart     = "cart"
)

// What a wrong answer looks like: a status that says so, or a body that does
// not have what was asked for, under a status that says all is well.
const (
	wrongStatus = "status"
	wrongBody   = "body"
)

// settings is what the environment says, read once at the start.
type settings struct {
	port, version, role string
	checkout            *url.URL // whom a cart calls
	payHost             string
	payKey              string

	startAfter   time.Duration
	answerAfter  time.Duration
	cpuPerAnswer time.Duration
	wrongAnswers string
	holdMiB      int
	hangPath     string
	memoryPath   string
	finish       bool // on SIGTERM
}

// read takes the settings from the environment. A value that it cannot use is
// an error that names the variable, so that a fault with a typing error never
// passes for a shop without one.
func read(env func(string) string) (settings, error) {
	or := func(name, otherwise string) string {
		if value := env(name); value != "" {
			return value
		}
		return otherwise
	}
	set := settings{
		port:         or("PORT", "8080"),
		version:      or("VERSION", "dev"),
		role:         or("ROLE", checkout),
		payHost:      env("PAY_HOST"),
		payKey:       env("PAY_KEY"),
		wrongAnswers: env("WRONG_ANSWERS"),
		hangPath:     env("HANG_PATH"),
		memoryPath:   env("MEMORY_PATH"),
	}
	if _, err := strconv.ParseUint(set.port, 10, 16); err != nil {
		return set, fmt.Errorf("PORT is %q: write a port's number, such as 8080", set.port)
	}
	switch set.role {
	case checkout:
	case cart:
		address, err := url.Parse(env("CHECKOUT"))
		if err != nil || address.Scheme != "http" || address.Host == "" {
			return set, fmt.Errorf("CHECKOUT is %q: a cart needs the checkout's address, such as http://checkout", env("CHECKOUT"))
		}
		set.checkout = address
	default:
		return set, fmt.Errorf("ROLE is %q: write %s or %s", set.role, checkout, cart)
	}

	for name, to := range map[string]*time.Duration{
		"START_AFTER":    &set.startAfter,
		"ANSWER_AFTER":   &set.answerAfter,
		"CPU_PER_ANSWER": &set.cpuPerAnswer,
	} {
		long, err := time.ParseDuration(or(name, "0s"))
		if err != nil || long < 0 {
			return set, fmt.Errorf("%s is %q: write a time, such as 200ms or 5s", name, env(name))
		}
		*to = long
	}
	switch set.wrongAnswers {
	case "", wrongStatus, wrongBody:
	default:
		return set, fmt.Errorf("WRONG_ANSWERS is %q: write %s or %s, or leave it out", set.wrongAnswers, wrongStatus, wrongBody)
	}
	held, err := strconv.ParseUint(or("HOLD_MIB", "0"), 10, 20)
	if err != nil {
		return set, fmt.Errorf("HOLD_MIB is %q: write a number of MiB, such as 200", env("HOLD_MIB"))
	}
	set.holdMiB = int(held)
	for name, path := range map[string]string{"HANG_PATH": set.hangPath, "MEMORY_PATH": set.memoryPath} {
		if path != "" && !strings.HasPrefix(path, "/fault/") {
			return set, fmt.Errorf("%s is %q: write a path that begins with /fault/, such as /fault/now", name, path)
		}
	}
	if set.hangPath != "" && set.hangPath == set.memoryPath {
		return set, fmt.Errorf("HANG_PATH and MEMORY_PATH are both %q: give each a path of its own", set.hangPath)
	}
	switch onSigterm := or("ON_SIGTERM", "finish"); onSigterm {
	case "finish":
		set.finish = true
	case "stop":
	default:
		return set, fmt.Errorf("ON_SIGTERM is %q: write finish or stop", onSigterm)
	}
	return set, nil
}
