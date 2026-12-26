// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"bufio"
	"encoding/json"
	"flag"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"sync"
	"syscall"
	"time"
)

type answer struct {
	At      int64  `json:"at"` // milliseconds of the clock when it was sent
	Took    int64  `json:"took"`
	Status  int    `json:"status"`
	Version string `json:"version,omitempty"`
	Error   string `json:"error,omitempty"`
}

// load sends at a fixed rate, whatever the answers do, until SIGTERM. With
// -fresh each request opens a connection of its own; without it, connections
// are kept open and used again. Go sends a GET again by itself when a kept
// connection turns out to be closed, and never a POST that it had begun to
// write, so a POST shows what a caller without a second try sees.
func load(args []string) {
	flags := flag.NewFlagSet("load", flag.ExitOnError)
	url := flags.String("url", "", "whom to call")
	rate := flags.Int("rate", 50, "requests a second")
	fresh := flags.Bool("fresh", false, "a connection for each request")
	method := flags.String("method", "GET", "GET or POST")
	timeout := flags.Duration("timeout", 5*time.Second, "how long one request may take")
	_ = flags.Parse(args)

	transport := &http.Transport{
		DialContext:         (&net.Dialer{Timeout: *timeout}).DialContext,
		DisableKeepAlives:   *fresh,
		MaxIdleConnsPerHost: 64,
		IdleConnTimeout:     10 * time.Minute,
	}
	client := &http.Client{Transport: transport, Timeout: *timeout}
	out := bufio.NewWriter(os.Stdout)
	lines := make(chan answer, 4096)
	written := make(chan struct{})
	go func() {
		encoder := json.NewEncoder(out)
		tick := time.NewTicker(time.Second)
		defer close(written)
		for {
			select {
			case line, open := <-lines:
				if !open {
					_ = out.Flush()
					return
				}
				_ = encoder.Encode(line)
			case <-tick.C:
				_ = out.Flush()
			}
		}
	}()

	stop := make(chan os.Signal, 1)
	signal.Notify(stop, syscall.SIGTERM, syscall.SIGINT)
	var going sync.WaitGroup
	tick := time.NewTicker(time.Second / time.Duration(*rate))
	log.Printf("%s %s at %d a second, fresh connections: %v", *method, *url, *rate, *fresh)
	for {
		select {
		case <-stop:
			going.Wait()
			close(lines)
			<-written
			return
		case at := <-tick.C:
			going.Add(1)
			go func() {
				defer going.Done()
				line := answer{At: at.UnixMilli()}
				var body io.Reader
				if *method == "POST" {
					body = strings.NewReader(`{"order":"test-0001"}`)
				}
				request, err := http.NewRequest(*method, *url, body)
				if err != nil {
					log.Fatal(err)
				}
				response, err := client.Do(request)
				if err != nil {
					line.Error = err.Error()
				} else {
					_, err = io.Copy(io.Discard, response.Body)
					response.Body.Close()
					line.Status, line.Version = response.StatusCode, response.Header.Get("Shop-Version")
					if err != nil {
						line.Error = err.Error()
					}
				}
				line.Took = time.Since(at).Milliseconds()
				lines <- line
			}()
		}
	}
}
