// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// Clients for the door's bounds (design 19.5), for CI's job `door` alone.
// Each writes one JSON object of what it saw to --out, and the job reads it:
//
//	standin load --url <url> --token <jwt> --ca <pem> --count N [--header k:v]… --out <file>
//	    N requests at once, each on a connection of its own, over HTTP/1.1:
//	    each request's status, how long it took, the start of its body,
//	    whether its answer carried a header of Envoy's, and its retry-after,
//	    tenir-door-refusal and location; and in "door" every value of every
//	    tenir-door-* header and of the marker x-test-refusal-sent-by-driver.
//	standin streams --addr <host:port> --ca <pem> --path <path> --token <jwt> --streams N [--header k:v]… --out <file>
//	    one HTTP/2 connection, by prior knowledge when the door offers no
//	    ALPN, that opens N streams at once, without waiting for any: the
//	    door's SETTINGS_MAX_CONCURRENT_STREAMS, each stream's status, and each
//	    reset by its error code; and each stream's answer in "answers": its
//	    status, the start of its body, its retry-after, tenir-door-refusal and
//	    location, and when it ended.
//	standin hold --addr <host:port> [--tls] [--ca <pem>] [--send <text>] --limit <duration> --out <file>
//	    one connection that sends --send (Go's quoted string syntax: \r\n),
//	    or nothing, and waits: when the door's answer began, if it sent one,
//	    when the door closed the connection, and what it sent.
//	standin conns --addr <host:port> --ca <pem> --count N --path <path> --token <jwt>
//	    --status-url <url> --ready-url <url> --out <file> --release <file> --hold <duration>
//	    N connections at once, held: how many the door took, and of those how
//	    many it closed, when and how; then, while they are held, a request on
//	    one it took, a new connection, the status URL and the readiness URL.
//	    It writes --out, holds the connections until --release exists or
//	    --hold has passed, and writes what it then holds to
//	    <--out without .json>-at-release.json.
//
// The door's name is always agents.tenir-door.svc, checked against --ca.
package main

import (
	"bufio"
	"bytes"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"golang.org/x/net/http2"
	"golang.org/x/net/http2/hpack"
)

const doorName = "agents.tenir-door.svc"

var clients = map[string]func([]string){
	"load":    load,
	"streams": streams,
	"hold":    hold,
	"conns":   conns,
}

// headerFlags is a repeatable --header name:value.
type headerFlags [][2]string

func (h *headerFlags) String() string { return fmt.Sprint(*h) }

func (h *headerFlags) Set(v string) error {
	name, value, ok := strings.Cut(v, ":")
	if !ok {
		return fmt.Errorf("--header %q is not name:value", v)
	}
	*h = append(*h, [2]string{strings.ToLower(strings.TrimSpace(name)), strings.TrimSpace(value)})
	return nil
}

func tlsTo(ca string, protos ...string) *tls.Config {
	config := &tls.Config{ServerName: doorName, NextProtos: protos, MinVersion: tls.VersionTLS12}
	if ca != "" {
		pem, err := os.ReadFile(ca)
		if err != nil {
			log.Fatal(err)
		}
		pool := x509.NewCertPool()
		pool.AppendCertsFromPEM(pem)
		config.RootCAs = pool
	}
	return config
}

func writeJSON(path string, v any) {
	text, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		log.Fatal(err)
	}
	next := path + ".next"
	if err := os.WriteFile(next, append(text, '\n'), 0o644); err != nil {
		log.Fatal(err)
	}
	if err := os.Rename(next, path); err != nil {
		log.Fatal(err)
	}
}

func nowMs() int64 { return time.Now().UnixMilli() }

// envoyHeaders is the names of the headers of Envoy's in an answer.
func envoyHeaders(h http.Header) []string {
	var names []string
	for name := range h {
		if strings.HasPrefix(strings.ToLower(name), "x-envoy-") {
			names = append(names, strings.ToLower(name))
		}
	}
	return names
}

// refusal is what tells the door's own refusal in an answer's headers.
type refusal struct {
	RetryAfter string `json:"retry_after,omitempty"`
	Refusal    string `json:"refusal,omitempty"`
	Location   string `json:"location,omitempty"`
}

func refusalOf(get func(string) string) refusal {
	return refusal{RetryAfter: get("retry-after"), Refusal: get("tenir-door-refusal"), Location: get("location")}
}

// doorHeaders is every value of every header of the door's in an answer,
// and of the stand-in driver's marker that it forged one.
func doorHeaders(h http.Header) map[string][]string {
	found := map[string][]string{}
	for name, values := range h {
		name = strings.ToLower(name)
		if strings.HasPrefix(name, "tenir-door-") || name == "x-test-refusal-sent-by-driver" {
			found[name] = values
		}
	}
	return found
}

func head(b []byte) string {
	if len(b) > 200 {
		b = b[:200]
	}
	return string(b)
}

func load(args []string) {
	flags := flag.NewFlagSet("load", flag.ExitOnError)
	url := flags.String("url", "", "the URL every request asks")
	token := flags.String("token", "", "the bearer token")
	ca := flags.String("ca", "", "the CA of the door's serving certificate")
	count := flags.Int("count", 1, "how many requests at once")
	out := flags.String("out", "", "where to write what came back")
	var headers headerFlags
	flags.Var(&headers, "header", "a request header, name:value")
	_ = flags.Parse(args)
	type result struct {
		Status  int                 `json:"status"`
		Started int64               `json:"started"`
		Ms      int64               `json:"ms"`
		Body    string              `json:"body"`
		Envoy   []string            `json:"envoy,omitempty"`
		Door    map[string][]string `json:"door,omitempty"`
		Error   string              `json:"error,omitempty"`
		refusal
	}
	results := make([]result, *count)
	start := make(chan struct{})
	var wg sync.WaitGroup
	for i := range results {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			// A connection of its own, over HTTP/1.1.
			client := &http.Client{Transport: &http.Transport{
				TLSClientConfig:   tlsTo(*ca, "http/1.1"),
				DisableKeepAlives: true,
				TLSNextProto:      map[string]func(string, *tls.Conn) http.RoundTripper{},
			}, Timeout: 120 * time.Second}
			request, err := http.NewRequest(http.MethodGet, *url, nil)
			if err != nil {
				log.Fatal(err)
			}
			request.Host = doorName
			request.Header.Set("authorization", "Bearer "+*token)
			for _, h := range headers {
				request.Header.Set(h[0], h[1])
			}
			<-start
			began := nowMs()
			response, err := client.Do(request)
			r := result{Started: began}
			if err != nil {
				r.Error = err.Error()
			} else {
				body, _ := io.ReadAll(response.Body)
				_ = response.Body.Close()
				r.Status = response.StatusCode
				r.Body = head(body)
				r.Envoy = envoyHeaders(response.Header)
				r.Door = doorHeaders(response.Header)
				r.refusal = refusalOf(response.Header.Get)
			}
			r.Ms = nowMs() - began
			results[i] = r
		}(i)
	}
	close(start)
	wg.Wait()
	writeJSON(*out, results)
}

func streams(args []string) {
	flags := flag.NewFlagSet("streams", flag.ExitOnError)
	addr := flags.String("addr", "", "the door's address")
	ca := flags.String("ca", "", "the CA of the door's serving certificate")
	path := flags.String("path", "/", "the path of every stream")
	token := flags.String("token", "", "the bearer token")
	count := flags.Int("streams", 1, "how many streams to open at once")
	wait := flags.Duration("wait", 60*time.Second, "how long to wait for every stream to end")
	out := flags.String("out", "", "where to write what came back")
	var headers headerFlags
	flags.Var(&headers, "header", "a request header, name:value")
	_ = flags.Parse(args)

	conn, err := tls.Dial("tcp", *addr, tlsTo(*ca, "h2"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	// The door offers no ALPN: a caller that speaks HTTP/2 to it does so by
	// prior knowledge, and Envoy's codec tells it by the preface.
	negotiated := conn.ConnectionState().NegotiatedProtocol
	if _, err := io.WriteString(conn, http2.ClientPreface); err != nil {
		log.Fatal(err)
	}
	var writing sync.Mutex
	framer := http2.NewFramer(conn, conn)
	framer.ReadMetaHeaders = hpack.NewDecoder(4096, nil)
	// A window large enough that the door never waits on this client.
	const window = 1 << 30
	if err := framer.WriteSettings(http2.Setting{ID: http2.SettingInitialWindowSize, Val: window}); err != nil {
		log.Fatal(err)
	}
	if err := framer.WriteWindowUpdate(0, window-65535); err != nil {
		log.Fatal(err)
	}
	// The door's SETTINGS, which this client acknowledges before it opens a
	// stream: the cap holds from then.
	maxStreams := int64(-1)
	for {
		frame, err := framer.ReadFrame()
		if err != nil {
			log.Fatal(err)
		}
		if settings, ok := frame.(*http2.SettingsFrame); ok && !settings.IsAck() {
			if v, ok := settings.Value(http2.SettingMaxConcurrentStreams); ok {
				maxStreams = int64(v)
			}
			if err := framer.WriteSettingsAck(); err != nil {
				log.Fatal(err)
			}
			break
		}
	}
	type stream struct {
		Status int      `json:"status,omitempty"`
		Reset  string   `json:"reset,omitempty"`
		Envoy  []string `json:"envoy,omitempty"`
		Ended  bool     `json:"ended"`
		Ms     int64    `json:"ms"`
		Body   string   `json:"body,omitempty"`
		refusal
	}
	var mu sync.Mutex
	found := map[uint32]*stream{}
	goaway, readError := "", ""
	frames := map[string]int{}
	done := make(chan struct{})
	began := nowMs()
	go func() {
		defer close(done)
		for {
			frame, err := framer.ReadFrame()
			if err != nil {
				mu.Lock()
				readError = err.Error()
				mu.Unlock()
				return
			}
			mu.Lock()
			frames[frame.Header().Type.String()]++
			get := func(id uint32) *stream {
				if found[id] == nil {
					found[id] = &stream{}
				}
				return found[id]
			}
			switch f := frame.(type) {
			case *http2.MetaHeadersFrame:
				s := get(f.StreamID)
				if status, err := strconv.Atoi(f.PseudoValue("status")); err == nil {
					s.Status = status
				}
				fields := map[string]string{}
				for _, field := range f.RegularFields() {
					if strings.HasPrefix(field.Name, "x-envoy-") {
						s.Envoy = append(s.Envoy, field.Name)
					}
					fields[field.Name] = field.Value
				}
				s.refusal = refusalOf(func(name string) string { return fields[name] })
				if f.StreamEnded() {
					s.Ended, s.Ms = true, nowMs()-began
				}
			case *http2.DataFrame:
				s := get(f.StreamID)
				if len(s.Body) < 200 {
					s.Body = head(append([]byte(s.Body), f.Data()...))
				}
				if f.StreamEnded() {
					s.Ended, s.Ms = true, nowMs()-began
				}
			case *http2.RSTStreamFrame:
				s := get(f.StreamID)
				s.Reset, s.Ms = f.ErrCode.String(), nowMs()-began
			case *http2.GoAwayFrame:
				goaway = fmt.Sprintf("%s, last stream %d, %q", f.ErrCode, f.LastStreamID, f.DebugData())
			case *http2.PingFrame:
				if !f.IsAck() {
					writing.Lock()
					_ = framer.WritePing(true, f.Data)
					writing.Unlock()
				}
			case *http2.SettingsFrame:
				if !f.IsAck() {
					writing.Lock()
					_ = framer.WriteSettingsAck()
					writing.Unlock()
				}
			}
			all := len(found) == *count
			for _, s := range found {
				all = all && (s.Ended || s.Reset != "")
			}
			mu.Unlock()
			if all {
				return
			}
		}
	}()
	// Every stream at once, without waiting for an answer.
	var block bytes.Buffer
	encoder := hpack.NewEncoder(&block)
	for i := 0; i < *count; i++ {
		block.Reset()
		fields := [][2]string{{":method", "GET"}, {":scheme", "https"}, {":authority", doorName}, {":path", *path},
			{"authorization", "Bearer " + *token}}
		fields = append(fields, headers...)
		for _, f := range fields {
			if err := encoder.WriteField(hpack.HeaderField{Name: f[0], Value: f[1]}); err != nil {
				log.Fatal(err)
			}
		}
		writing.Lock()
		err := framer.WriteHeaders(http2.HeadersFrameParam{StreamID: uint32(2*i + 1), BlockFragment: block.Bytes(),
			EndStream: true, EndHeaders: true})
		writing.Unlock()
		if err != nil {
			log.Fatal(err)
		}
	}
	select {
	case <-done:
	case <-time.After(*wait):
	}
	_ = conn.Close()
	<-done
	mu.Lock()
	defer mu.Unlock()
	statuses, resets := map[string]int{}, map[string]int{}
	envoy, unanswered := 0, 0
	answers := []*stream{}
	for i := 0; i < *count; i++ {
		s := found[uint32(2*i+1)]
		if s != nil {
			answers = append(answers, s)
		}
		switch {
		case s == nil:
			unanswered++
		case s.Reset != "":
			resets[s.Reset]++
		case s.Ended:
			statuses[strconv.Itoa(s.Status)]++
		default:
			unanswered++
		}
		if s != nil && len(s.Envoy) > 0 {
			envoy++
		}
	}
	writeJSON(*out, map[string]any{"alpn": negotiated, "max_concurrent_streams": maxStreams, "opened": *count, "statuses": statuses,
		"resets": resets, "unanswered": unanswered, "goaway": goaway, "with_envoy_headers": envoy,
		"read_error": readError, "frames": frames, "answers": answers,
		"ms": nowMs() - began})
}

func hold(args []string) {
	flags := flag.NewFlagSet("hold", flag.ExitOnError)
	addr := flags.String("addr", "", "the door's address")
	useTLS := flags.Bool("tls", false, "finish a TLS handshake first")
	ca := flags.String("ca", "", "the CA of the door's serving certificate")
	send := flags.String("send", "", "what to send, in Go's quoted string syntax")
	limit := flags.Duration("limit", 120*time.Second, "how long to wait for the door to close the connection")
	out := flags.String("out", "", "where to write what came back")
	_ = flags.Parse(args)
	text, err := strconv.Unquote(`"` + *send + `"`)
	if err != nil {
		log.Fatal(err)
	}
	result := map[string]any{"tls": *useTLS, "sent": text}
	began := time.Now()
	var conn net.Conn
	conn, err = net.Dial("tcp", *addr)
	if err != nil {
		log.Fatal(err)
	}
	if *useTLS {
		secure := tls.Client(conn, tlsTo(*ca, "http/1.1"))
		if err := secure.Handshake(); err != nil {
			log.Fatal(err)
		}
		conn = secure
		result["handshake_ms"] = time.Since(began).Milliseconds()
	}
	if _, err := io.WriteString(conn, text); err != nil {
		log.Fatal(err)
	}
	sentAt := time.Now()
	_ = conn.SetReadDeadline(began.Add(*limit))
	// The door's answer, if it sends one, comes before it closes the
	// connection, and Envoy may wait for the caller to close first (an
	// HTTP/1.1 connection manager's delayed_close_timeout, one second by
	// default): both moments are kept.
	var first [1]byte
	n, err := conn.Read(first[:])
	var got []byte
	if n > 0 {
		result["answered_after_ms"] = time.Since(sentAt).Milliseconds()
		rest, restErr := io.ReadAll(conn)
		got, err = append(first[:n], rest...), restErr
	}
	result["received"] = head(got)
	result["closed_after_ms"] = time.Since(sentAt).Milliseconds()
	var timeout net.Error
	result["closed_by_the_door"] = !(errors.As(err, &timeout) && timeout.Timeout())
	if err != nil {
		result["error"] = err.Error()
	}
	writeJSON(*out, result)
}

func conns(args []string) {
	flags := flag.NewFlagSet("conns", flag.ExitOnError)
	addr := flags.String("addr", "", "the door's address")
	ca := flags.String("ca", "", "the CA of the door's serving certificate")
	count := flags.Int("count", 1, "how many connections at once")
	path := flags.String("path", "/", "the path of the request on a held connection")
	token := flags.String("token", "", "the bearer token")
	statusURL := flags.String("status-url", "", "the status listener's URL to ask while the connections are held")
	readyURL := flags.String("ready-url", "", "the readiness URL to ask while the connections are held")
	out := flags.String("out", "", "where to write what came back")
	release := flags.String("release", "", "a file whose existence ends the hold")
	holdFor := flags.Duration("hold", 40*time.Second, "how long to hold at most")
	_ = flags.Parse(args)
	config := tlsTo(*ca, "http/1.1")
	// One connection the door takes is kept for a request; every other one
	// is read until the door closes it, which records when and how.
	type watched struct {
		conn   *tls.Conn
		closed int64 // ms after its handshake, or -1 while open
		why    string
	}
	var mu sync.Mutex
	var all []*watched
	var asking *tls.Conn
	failures := map[string]int{}
	var wg sync.WaitGroup
	gate := make(chan struct{}, 64)
	began := time.Now()
	for i := 0; i < *count; i++ {
		wg.Add(1)
		gate <- struct{}{}
		go func() {
			defer wg.Done()
			defer func() { <-gate }()
			dialer := &net.Dialer{Timeout: 10 * time.Second}
			conn, err := tls.DialWithDialer(dialer, "tcp", *addr, config)
			if err != nil {
				mu.Lock()
				failures[shortError(err)]++
				mu.Unlock()
				return
			}
			opened := time.Now()
			mu.Lock()
			if asking == nil {
				asking = conn
				mu.Unlock()
				return
			}
			w := &watched{conn: conn, closed: -1}
			all = append(all, w)
			mu.Unlock()
			go func() {
				var one [1]byte
				_, err := conn.Read(one[:])
				mu.Lock()
				w.closed = time.Since(opened).Milliseconds()
				w.why = "data"
				if err != nil {
					w.why = shortError(err)
				}
				mu.Unlock()
			}()
		}()
	}
	wg.Wait()
	opened := time.Since(began).Milliseconds()
	time.Sleep(time.Second)
	// What the door holds now, and what it closed, when and how.
	tally := func() map[string]any {
		mu.Lock()
		defer mu.Unlock()
		open, after := 0, []int64{}
		why := map[string]int{}
		for _, w := range all {
			if w.closed < 0 {
				open++
				continue
			}
			after = append(after, w.closed)
			why[w.why]++
		}
		if asking != nil {
			open++
		}
		low, high := int64(-1), int64(-1)
		for _, a := range after {
			if low < 0 || a < low {
				low = a
			}
			if a > high {
				high = a
			}
		}
		return map[string]any{"held": open, "closed_after_handshake": len(after), "closed_ms_lowest": low,
			"closed_ms_highest": high, "closed_how": why}
	}
	result := tally()
	result["asked"], result["refused_at_handshake"], result["open_ms"] = *count, failures, opened
	ask := func(conn *tls.Conn) string {
		_ = conn.SetDeadline(time.Now().Add(10 * time.Second))
		defer func() { _ = conn.SetDeadline(time.Time{}) }()
		fmt.Fprintf(conn, "GET %s HTTP/1.1\r\nHost: %s\r\nAuthorization: Bearer %s\r\nx-test-answer: own\r\n\r\n",
			*path, doorName, *token)
		response, err := http.ReadResponse(bufio.NewReader(conn), nil)
		if err != nil {
			return "closed: " + shortError(err)
		}
		_, _ = io.Copy(io.Discard, response.Body)
		_ = response.Body.Close()
		return fmt.Sprintf("answered %d", response.StatusCode)
	}
	// A request on a connection the door holds.
	if asking != nil {
		result["held_request"] = ask(asking)
	}
	// A new connection, and a request on it if the door takes it.
	dialer := &net.Dialer{Timeout: 5 * time.Second}
	if conn, err := tls.DialWithDialer(dialer, "tcp", *addr, config); err != nil {
		result["new_connection"] = "refused: " + shortError(err)
	} else {
		result["new_connection"] = ask(conn)
		_ = conn.Close()
	}
	plain := &http.Client{Timeout: 5 * time.Second}
	for key, url := range map[string]string{"status": *statusURL, "ready": *readyURL} {
		response, err := plain.Get(url)
		if err != nil {
			result[key] = shortError(err)
			continue
		}
		_, _ = io.Copy(io.Discard, response.Body)
		_ = response.Body.Close()
		result[key] = response.StatusCode
	}
	writeJSON(*out, result)
	deadline := time.Now().Add(*holdFor)
	for time.Now().Before(deadline) {
		if _, err := os.Stat(*release); err == nil {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	final := tally()
	final["held_for_ms"] = time.Since(began).Milliseconds()
	writeJSON(strings.TrimSuffix(*out, ".json")+"-at-release.json", final)
	mu.Lock()
	for _, w := range all {
		_ = w.conn.Close()
	}
	mu.Unlock()
	if asking != nil {
		_ = asking.Close()
	}
}

// shortError is an error's text without the addresses that make each one
// differ.
func shortError(err error) string {
	text := err.Error()
	switch {
	case errors.Is(err, io.EOF), strings.Contains(text, "EOF"):
		return "EOF"
	case strings.Contains(text, "connection reset"):
		return "connection reset"
	case strings.Contains(text, "broken pipe"):
		return "broken pipe"
	case strings.Contains(text, "timeout"):
		return "timeout"
	}
	return text
}
