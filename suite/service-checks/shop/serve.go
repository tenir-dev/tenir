// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"context"
	"fmt"
	"log"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"syscall"
	"time"
)

func env(name, otherwise string) string {
	if value := os.Getenv(name); value != "" {
		return value
	}
	return otherwise
}

func millis(name string) time.Duration {
	n, err := strconv.Atoi(env(name, "0"))
	if err != nil {
		log.Fatalf("%s: %v", name, err)
	}
	return time.Duration(n) * time.Millisecond
}

// serve listens on PORT. START_MS is how long it takes to be ready, WAIT_MS
// how long an answer waits, WORK_MS how much CPU one costs, and STOP what it
// does on SIGTERM: exit at once, finish what it answers, or ignore it.
func serve() {
	started := time.Now()
	version, start := env("VERSION", "v0"), millis("START_MS")
	wait, work := millis("WAIT_MS"), millis("WORK_MS")
	if hold, _ := strconv.Atoi(env("HOLD_MIB", "0")); hold > 0 {
		held = make([]byte, hold<<20)
		for i := range held {
			held[i] = byte(i)
		}
	}
	mux := http.NewServeMux()
	mux.HandleFunc("/healthz", func(w http.ResponseWriter, _ *http.Request) {
		if time.Since(started) < start {
			http.Error(w, "starting", http.StatusServiceUnavailable)
			return
		}
		fmt.Fprintln(w, "ok")
	})
	mux.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) {
		time.Sleep(wait)
		for until := time.Now().Add(work); time.Now().Before(until); {
		}
		w.Header().Set("Shop-Version", version)
		fmt.Fprintf(w, "{\"paid\": true, \"version\": %q, \"copy\": %q}\n", version, os.Getenv("HOSTNAME"))
	})
	server := &http.Server{Addr: ":" + env("PORT", "8080"), Handler: mux}
	stop := make(chan os.Signal, 1)
	signal.Notify(stop, syscall.SIGTERM)
	go func() {
		<-stop
		log.Printf("SIGTERM after %s", time.Since(started))
		switch env("STOP", "exit") {
		case "exit":
			os.Exit(0)
		case "finish":
			ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
			defer cancel()
			_ = server.Shutdown(ctx)
			os.Exit(0)
		}
	}()
	log.Printf("%s listens on %s", version, server.Addr)
	if err := server.ListenAndServe(); err != http.ErrServerClosed {
		log.Fatal(err)
	}
	select {}
}

var held []byte
