// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// start opens a process against dir, as a restart does.
func start(t *testing.T, dir string) (*httptest.Server, *store) {
	t.Helper()
	s, err := openStore(dir)
	if err != nil {
		t.Fatal(err)
	}
	srv := httptest.NewServer(s.handler())
	t.Cleanup(func() { srv.Close(); s.file.Close() })
	return srv, s
}

func do(t *testing.T, method, url, body string) (int, string) {
	t.Helper()
	req, err := http.NewRequest(method, url, strings.NewReader(body))
	if err != nil {
		t.Fatal(err)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	b, _ := io.ReadAll(resp.Body)
	return resp.StatusCode, string(b)
}

func whoami(t *testing.T, url string) map[string]any {
	t.Helper()
	code, body := do(t, "GET", url+"/whoami", "")
	if code != 200 {
		t.Fatalf("whoami: %d", code)
	}
	var m map[string]any
	if err := json.Unmarshal([]byte(body), &m); err != nil {
		t.Fatal(err)
	}
	return m
}

func TestHealthz(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	if code, _ := do(t, "GET", srv.URL+"/healthz", ""); code != 200 {
		t.Fatalf("healthz: %d", code)
	}
}

func TestNotes(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	if code, body := do(t, "GET", srv.URL+"/notes", ""); code != 200 || strings.TrimSpace(body) != "[]" {
		t.Fatalf("empty list: %d %q", code, body)
	}
	for i, note := range []string{"first", "second\nwith a line break", "ünï"} {
		code, body := do(t, "POST", srv.URL+"/notes", note)
		if code != 201 || strings.TrimSpace(body) != `{"n":`+string(rune('1'+i))+`}` {
			t.Fatalf("post %d: %d %q", i, code, body)
		}
	}
	_, body := do(t, "GET", srv.URL+"/notes", "")
	var all []string
	if err := json.Unmarshal([]byte(body), &all); err != nil {
		t.Fatal(err)
	}
	if len(all) != 3 || all[0] != "first" || all[1] != "second\nwith a line break" || all[2] != "ünï" {
		t.Fatalf("list: %q", all)
	}
	code, body := do(t, "GET", srv.URL+"/notes/2", "")
	if code != 200 || !strings.Contains(body, `"note":"second\nwith a line break"`) {
		t.Fatalf("note 2: %d %q", code, body)
	}
	for _, p := range []string{"/notes/0", "/notes/4", "/notes/-1", "/notes/x", "/notes/"} {
		if code, _ := do(t, "GET", srv.URL+p, ""); code != 404 {
			t.Errorf("%s: %d, want 404", p, code)
		}
	}
	if code, _ := do(t, "POST", srv.URL+"/notes", "\xff\xfe"); code != 400 {
		t.Errorf("a note that is not text: %d, want 400", code)
	}
	if code, _ := do(t, "POST", srv.URL+"/notes", strings.Repeat("a", maxNote+1)); code != 413 {
		t.Errorf("a note over the limit: %d, want 413", code)
	}
	if code, _ := do(t, "POST", srv.URL+"/notes", ""); code != 201 {
		t.Errorf("an empty note: %d, want 201", code)
	}
}

func TestOtherPathsAndMethods(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	for _, c := range []struct {
		method, path string
		want         int
	}{
		{"GET", "/", 404},
		{"GET", "/nope", 404},
		{"POST", "/nope", 404},
		{"POST", "/healthz", 405},
		{"DELETE", "/notes", 405},
		{"PUT", "/notes/1", 405},
		{"POST", "/whoami", 405},
		{"POST", "/slow?seconds=0", 405},
		{"PATCH", "/anything", 405},
		{"DELETE", "/nope", 405},
	} {
		if code, _ := do(t, c.method, srv.URL+c.path, ""); code != c.want {
			t.Errorf("%s %s: %d, want %d", c.method, c.path, code, c.want)
		}
	}
}

func TestNotesSurviveARestart(t *testing.T) {
	dir := t.TempDir()
	first, s1 := start(t, dir)
	do(t, "POST", first.URL+"/notes", "one")
	do(t, "POST", first.URL+"/notes", "two")
	first.Close()
	s1.file.Close()

	second, _ := start(t, dir)
	_, body := do(t, "GET", second.URL+"/notes", "")
	if strings.TrimSpace(body) != `["one","two"]` {
		t.Fatalf("after a restart: %q", body)
	}
	if code, body := do(t, "POST", second.URL+"/notes", "three"); code != 201 || strings.TrimSpace(body) != `{"n":3}` {
		t.Fatalf("next number: %d %q", code, body)
	}
}

func TestIdIsStableAndStartsCount(t *testing.T) {
	dir := t.TempDir()
	var ids []any
	for want := 1; want <= 3; want++ {
		srv, s := start(t, dir)
		w := whoami(t, srv.URL)
		if int(w["starts"].(float64)) != want {
			t.Errorf("starts: %v, want %d", w["starts"], want)
		}
		ids = append(ids, w["id"])
		if h, _ := os.Hostname(); w["hostname"] != h {
			t.Errorf("hostname: %v, want %v", w["hostname"], h)
		}
		if w["uptime_seconds"].(float64) < 0 {
			t.Errorf("uptime: %v", w["uptime_seconds"])
		}
		srv.Close()
		s.file.Close()
	}
	if ids[0] == "" || ids[0] != ids[1] || ids[1] != ids[2] {
		t.Errorf("the id changed across starts: %v", ids)
	}
	other, _ := start(t, t.TempDir())
	if w := whoami(t, other.URL); w["id"] == ids[0] || int(w["starts"].(float64)) != 1 {
		t.Errorf("another directory shares an id or a count: %v", w)
	}
}

func TestEmptyDirectoryAndMissingDirectory(t *testing.T) {
	// A directory that does not exist yet is made.
	dir := filepath.Join(t.TempDir(), "a", "b")
	srv, _ := start(t, dir)
	if code, _ := do(t, "GET", srv.URL+"/notes", ""); code != 200 {
		t.Fatalf("list on a new directory: %d", code)
	}
}

func TestTornLastLineIsDropped(t *testing.T) {
	for name, tail := range map[string]string{
		"half a note":     `"a note that was cut o`,
		"not json at all": "\x00\x00\x00\x00",
		"a bare quote":    `"`,
		"a broken line":   "garbage\n",
		"only a new line": "\n",
		"half, then more": "\"cut\n\"after\"\n",
	} {
		t.Run(name, func(t *testing.T) {
			dir := t.TempDir()
			content := "\"one\"\n\"two\"\n" + tail
			if err := os.WriteFile(filepath.Join(dir, "notes.jsonl"), []byte(content), 0o644); err != nil {
				t.Fatal(err)
			}
			srv, _ := start(t, dir)
			_, body := do(t, "GET", srv.URL+"/notes", "")
			if strings.TrimSpace(body) != `["one","two"]` {
				t.Fatalf("after a torn line: %q", body)
			}
			// The next note must not join the torn text.
			if code, body := do(t, "POST", srv.URL+"/notes", "three"); code != 201 || strings.TrimSpace(body) != `{"n":3}` {
				t.Fatalf("post: %d %q", code, body)
			}
			raw, _ := os.ReadFile(filepath.Join(dir, "notes.jsonl"))
			if string(raw) != "\"one\"\n\"two\"\n\"three\"\n" {
				t.Fatalf("the file: %q", raw)
			}
		})
	}
}

func TestTornIdAndCountAreRemade(t *testing.T) {
	dir := t.TempDir()
	os.WriteFile(filepath.Join(dir, "id"), []byte("ab"), 0o644)
	os.WriteFile(filepath.Join(dir, "starts"), []byte("\x00"), 0o644)
	srv, _ := start(t, dir)
	w := whoami(t, srv.URL)
	if len(w["id"].(string)) != 32 || int(w["starts"].(float64)) != 1 {
		t.Fatalf("whoami: %v", w)
	}
}

func TestTwoProcessesOnOneDirectoryAreNotSafe(t *testing.T) {
	// Nothing locks the directory. Each process reads the notes once, at
	// its start, so each numbers the next note from what it saw: both
	// answer "3" and the file holds both lines. This test records that, so
	// that a reader knows what happens; it is not a promise.
	dir := t.TempDir()
	seed, s := start(t, dir)
	do(t, "POST", seed.URL+"/notes", "one")
	do(t, "POST", seed.URL+"/notes", "two")
	s.file.Close()
	a, _ := start(t, dir)
	b, _ := start(t, dir)
	_, bodyA := do(t, "POST", a.URL+"/notes", "from a")
	_, bodyB := do(t, "POST", b.URL+"/notes", "from b")
	if strings.TrimSpace(bodyA) != `{"n":3}` || strings.TrimSpace(bodyB) != `{"n":3}` {
		t.Fatalf("numbers: %q %q", bodyA, bodyB)
	}
	third, _ := start(t, dir)
	_, body := do(t, "GET", third.URL+"/notes", "")
	if !strings.Contains(body, "from a") || !strings.Contains(body, "from b") {
		t.Fatalf("a later start reads both: %q", body)
	}
}

func TestSlowStreamsALinePerSecondAndCaps(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	began := time.Now()
	resp, err := http.Get(srv.URL + "/slow?seconds=2")
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	buf := make([]byte, 64)
	n, _ := resp.Body.Read(buf)
	if first := time.Since(began); first < 900*time.Millisecond || first > 1900*time.Millisecond {
		t.Errorf("the first line came after %v, want about 1s", first)
	}
	rest, _ := io.ReadAll(resp.Body)
	lines := string(buf[:n]) + string(rest)
	if lines != "second 1 of 2\nsecond 2 of 2\n" {
		t.Errorf("lines: %q", lines)
	}
	if time.Since(began) < 1900*time.Millisecond {
		t.Errorf("the answer ended after %v, want about 2s", time.Since(began))
	}
	for _, p := range []string{"/slow", "/slow?seconds=x", "/slow?seconds=-1"} {
		if code, _ := do(t, "GET", srv.URL+p, ""); code != 400 {
			t.Errorf("%s: %d, want 400", p, code)
		}
	}
	if code, body := do(t, "GET", srv.URL+"/slow?seconds=0", ""); code != 200 || body != "" {
		t.Errorf("seconds=0: %d %q", code, body)
	}
}

func TestCapIsThreeHundred(t *testing.T) {
	if maxSlowSecs != 300 {
		t.Fatalf("cap: %d", maxSlowSecs)
	}
}

func TestServeAndHealthcheck(t *testing.T) {
	addr := make(chan net.Addr, 1)
	go serve(t.TempDir(), "127.0.0.1:0", func(a net.Addr) { addr <- a })
	a := <-addr
	_, port, _ := net.SplitHostPort(a.String())
	if got := healthcheck(port); got != 0 {
		t.Fatalf("healthcheck: %d", got)
	}
	if got := healthcheck("1"); got != 1 {
		t.Fatalf("healthcheck on a closed port: %d", got)
	}
}
