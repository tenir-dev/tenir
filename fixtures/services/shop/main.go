// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// A sample service for Tenir's tests: an HTTP server that keeps nothing
// between requests. One image is two services: the checkout, and the cart,
// which calls it. Its faults are plain environment variables. It uses nothing
// outside Go's standard library. See the README.
package main

import (
	"context"
	"errors"
	"fmt"
	"log"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"sync/atomic"
	"syscall"
	"time"
)

// maxFinish is how long the shop goes on with the answers it has begun once
// it is told to end. Whoever stops it gives it longer than that: Kubernetes
// kills a pod 30 seconds after SIGTERM when nothing says otherwise.
const maxFinish = 20 * time.Second

// lastCalls is how long the shop goes on taking requests once it is told to
// end, each answered with `Connection: close`. A caller that keeps its
// connection open then opens another one the next time, and never sends a
// request into a connection that is just being closed.
const lastCalls = 2 * time.Second

func main() {
	if len(os.Args) > 1 {
		if os.Args[1] != "healthcheck" {
			log.Fatalf("the shop knows no command %q: start it with none, or with healthcheck", os.Args[1])
		}
		address := "http://localhost:8080/healthz"
		if len(os.Args) > 2 {
			address = os.Args[2]
		}
		if err := healthcheck(address, os.Getenv("PORT")); err != nil {
			fmt.Println(err)
			os.Exit(1)
		}
		return
	}
	set, err := read(os.Getenv)
	if err != nil {
		log.Fatal(err)
	}
	listener, err := net.Listen("tcp", ":"+set.port)
	if err != nil {
		log.Fatal(err)
	}
	stop := make(chan os.Signal, 1)
	if set.finish {
		signal.Notify(stop, syscall.SIGTERM)
	}
	log.Printf("the shop's %s, version %s, serves http on %s", set.role, set.version, listener.Addr())
	if err := serve(listener, newShop(set), stop); err != nil {
		log.Fatal(err)
	}
}

// serve answers until stop says to end. Then it lets go of the connections
// that callers keep open, takes no new one, finishes the answers it has
// begun, and returns.
func serve(listener net.Listener, handler http.Handler, stop <-chan os.Signal) error {
	var ending atomic.Bool
	server := &http.Server{
		Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if ending.Load() {
				w.Header().Set("Connection", "close")
			}
			handler.ServeHTTP(w, r)
		}),
		ReadHeaderTimeout: 10 * time.Second,
	}
	served := make(chan error, 1)
	go func() { served <- server.Serve(listener) }()
	select {
	case err := <-served:
		return err
	case <-stop:
	}
	log.Print("told to end: finishing the answers that have begun")
	ending.Store(true)
	time.Sleep(lastCalls)
	ctx, cancel := context.WithTimeout(context.Background(), maxFinish)
	defer cancel()
	if err := server.Shutdown(ctx); err != nil {
		return fmt.Errorf("some answers were not finished in %s: %w", maxFinish, err)
	}
	return nil
}

// healthcheck is the image's HEALTHCHECK, since the image has no shell and no
// curl. The address is the one in the image, and PORT, when it is set, is
// where the shop listens instead.
func healthcheck(address, port string) error {
	asked, err := url.Parse(address)
	if err != nil {
		return err
	}
	if port == "" {
		port = asked.Port()
	}
	// The image has no resolver's files, so localhost is not looked up.
	asked.Host = net.JoinHostPort("127.0.0.1", port)
	client := http.Client{Timeout: 2 * time.Second}
	response, err := client.Get(asked.String())
	if err != nil {
		return err
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return errors.New("the shop is not ready: " + response.Status)
	}
	return nil
}
