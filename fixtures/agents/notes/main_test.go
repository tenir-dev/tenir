// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"bufio"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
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

// The exit path exists only in a build that names it, and a request to it
// ends the process with no answer.
func TestExitPathOnlyWhenBuiltWithIt(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	if code, _ := do(t, "GET", srv.URL+"/test/exit-now", ""); code != 404 {
		t.Errorf("without EXIT_PATH: %d, want 404", code)
	}
	exitPath = "/test/exit-now"
	ended := make(chan int, 1)
	exit = func(code int) {
		ended <- code
		// The process would be gone: the connection goes with no answer.
		panic(http.ErrAbortHandler)
	}
	t.Cleanup(func() { exitPath, exit = "", os.Exit })
	srv, _ = start(t, t.TempDir())
	if resp, err := http.Get(srv.URL + "/test/exit-now"); err == nil {
		resp.Body.Close()
		t.Errorf("an answer, %d, from a process that ended", resp.StatusCode)
	}
	if code := <-ended; code != 3 {
		t.Errorf("exit code %d, want 3", code)
	}
}

// The path the agent answers 503 on exists only in a build that names it.
func TestAnswer503PathOnlyWhenBuiltWithIt(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	if code, _ := do(t, "GET", srv.URL+"/test/answer-503", ""); code != 404 {
		t.Errorf("without ANSWER_503_PATH: %d, want 404", code)
	}
	answer503Path = "/test/answer-503"
	t.Cleanup(func() { answer503Path = "" })
	srv, _ = start(t, t.TempDir())
	code, body := do(t, "GET", srv.URL+"/test/answer-503", "")
	if code != 503 || body != answer503Body {
		t.Errorf("with ANSWER_503_PATH: %d %q, want 503 %q", code, body, answer503Body)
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
	if got := healthcheck(port, "/healthz"); got != 0 {
		t.Fatalf("healthcheck: %d", got)
	}
	if got := healthcheck(port, "http://localhost/healthz"); got != 0 {
		t.Fatalf("healthcheck on the image's address: %d", got)
	}
	if got := healthcheck(port, "/nothing-here"); got != 1 {
		t.Fatalf("healthcheck on a path that answers 404: %d", got)
	}
	if got := healthcheck("1", "/healthz"); got != 1 {
		t.Fatalf("healthcheck on a closed port: %d", got)
	}
}

// flaky is a notes file that fails on demand: a write that lands half its
// bytes and then fails (a full disk), a sync that fails after the whole line
// was written, and a truncate that fails.
type flaky struct {
	notesFile
	halfWrite, failSync, failTruncate bool
}

var errDisk = errors.New("no space left on device")

func (f *flaky) Write(p []byte) (int, error) {
	if f.halfWrite {
		n, _ := f.notesFile.Write(p[:len(p)/2])
		return n, errDisk
	}
	return f.notesFile.Write(p)
}

func (f *flaky) Sync() error {
	if f.failSync {
		return errDisk
	}
	return f.notesFile.Sync()
}

func (f *flaky) Truncate(n int64) error {
	if f.failTruncate {
		return errDisk
	}
	return f.notesFile.Truncate(n)
}

func flakyStart(t *testing.T) (string, *httptest.Server, *flaky) {
	t.Helper()
	dir := t.TempDir()
	srv, s := start(t, dir)
	f := &flaky{notesFile: s.file}
	s.file = f
	return dir, srv, f
}

func fileOf(t *testing.T, dir string) string {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join(dir, "notes.jsonl"))
	if err != nil {
		t.Fatal(err)
	}
	return string(raw)
}

func TestAPartialWriteLeavesNoTornLineForTheNextNote(t *testing.T) {
	dir, srv, f := flakyStart(t)
	if code, _ := do(t, "POST", srv.URL+"/notes", "before"); code != 201 {
		t.Fatalf("first note: %d", code)
	}
	f.halfWrite = true
	if code, _ := do(t, "POST", srv.URL+"/notes", "lost to a full disk"); code != 500 {
		t.Fatalf("a failed write: %d, want 500", code)
	}
	f.halfWrite = false
	if code, body := do(t, "POST", srv.URL+"/notes", "after"); code != 201 || strings.TrimSpace(body) != `{"n":2}` {
		t.Fatalf("the next note: %d %q", code, body)
	}
	if got := fileOf(t, dir); got != "\"before\"\n\"after\"\n" {
		t.Fatalf("the file holds a torn line: %q", got)
	}
	if code, _ := do(t, "GET", srv.URL+"/healthz", ""); code != 200 {
		t.Fatalf("healthz after a failure that was undone: %d", code)
	}
	again, _ := start(t, dir)
	if _, body := do(t, "GET", again.URL+"/notes", ""); strings.TrimSpace(body) != `["before","after"]` {
		t.Fatalf("after a restart: %q", body)
	}
}

func TestASyncThatFailsAfterAFullWriteLeavesNoLineBehind(t *testing.T) {
	dir, srv, f := flakyStart(t)
	f.failSync = true
	if code, _ := do(t, "POST", srv.URL+"/notes", "written, not synced"); code != 500 {
		t.Fatalf("a failed sync: %d, want 500", code)
	}
	f.failSync = false
	if code, body := do(t, "POST", srv.URL+"/notes", "next"); code != 201 || strings.TrimSpace(body) != `{"n":1}` {
		t.Fatalf("the next number must be what a restart reads: %d %q", code, body)
	}
	if got := fileOf(t, dir); got != "\"next\"\n" {
		t.Fatalf("the file: %q", got)
	}
	again, _ := start(t, dir)
	if _, body := do(t, "GET", again.URL+"/notes", ""); strings.TrimSpace(body) != `["next"]` {
		t.Fatalf("after a restart: %q", body)
	}
}

func TestAStoreThatCannotCutItsFileBackIsBroken(t *testing.T) {
	_, srv, f := flakyStart(t)
	if code, _ := do(t, "POST", srv.URL+"/notes", "fine"); code != 201 {
		t.Fatalf("first note: %d", code)
	}
	f.halfWrite, f.failTruncate = true, true
	if code, _ := do(t, "POST", srv.URL+"/notes", "torn"); code != 500 {
		t.Fatalf("the failed write: %d, want 500", code)
	}
	f.halfWrite, f.failTruncate = false, false
	if code, _ := do(t, "POST", srv.URL+"/notes", "refused"); code != 503 {
		t.Fatalf("a write to a broken store: %d, want 503", code)
	}
	if code, _ := do(t, "GET", srv.URL+"/healthz", ""); code != 503 {
		t.Fatalf("healthz of a broken store: %d, want 503", code)
	}
	if code, body := do(t, "GET", srv.URL+"/notes", ""); code != 200 || strings.TrimSpace(body) != `["fine"]` {
		t.Fatalf("reads still work: %d %q", code, body)
	}
}

func TestTheStoreHoldsAtMostTenThousandNotes(t *testing.T) {
	srv, s := start(t, t.TempDir())
	s.notes = make([]string, maxNotes-1)
	if code, body := do(t, "POST", srv.URL+"/notes", "the last"); code != 201 || strings.TrimSpace(body) != `{"n":10000}` {
		t.Fatalf("the 10,000th note: %d %q", code, body)
	}
	code, body := do(t, "POST", srv.URL+"/notes", "one too many")
	if code != 507 || !strings.Contains(body, "10000 notes") {
		t.Fatalf("a further note: %d %q, want 507 with the reason", code, body)
	}
	if code, _ := do(t, "GET", srv.URL+"/healthz", ""); code != 200 {
		t.Fatalf("a full store is still healthy: %d", code)
	}
}

func TestSlowIsCappedAtThreeHundredInItsFirstLine(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	resp, err := http.Get(srv.URL + "/slow?seconds=100000")
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	line, err := bufio.NewReader(resp.Body).ReadString('\n')
	if err != nil {
		t.Fatal(err)
	}
	if line != "second 1 of 300\n" {
		t.Fatalf("first line: %q", line)
	}
}

func TestConcurrentPostsAreNumberedOnceEach(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	const posts = 60
	numbers := make([]int, posts)
	var wg sync.WaitGroup
	for i := 0; i < posts; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			resp, err := http.Post(srv.URL+"/notes", "text/plain", strings.NewReader(fmt.Sprintf("note %d", i)))
			if err != nil {
				t.Error(err)
				return
			}
			defer resp.Body.Close()
			var got map[string]int
			if err := json.NewDecoder(resp.Body).Decode(&got); err != nil || resp.StatusCode != 201 {
				t.Errorf("post %d: %d %v", i, resp.StatusCode, err)
				return
			}
			numbers[i] = got["n"]
		}()
	}
	wg.Wait()
	seen := map[int]bool{}
	for _, n := range numbers {
		if n < 1 || n > posts || seen[n] {
			t.Fatalf("numbers are not one to %d, each once: %v", posts, numbers)
		}
		seen[n] = true
	}
	_, body := do(t, "GET", srv.URL+"/notes", "")
	var all []string
	if err := json.Unmarshal([]byte(body), &all); err != nil || len(all) != posts {
		t.Fatalf("the list: %d notes, %v", len(all), err)
	}
	have := map[string]bool{}
	for _, n := range all {
		have[n] = true
	}
	for i := 0; i < posts; i++ {
		if !have[fmt.Sprintf("note %d", i)] {
			t.Errorf("note %d is missing", i)
		}
	}
}

func process(t *testing.T, url string) map[string]any {
	t.Helper()
	code, body := do(t, "GET", url+"/process", "")
	if code != 200 {
		t.Fatalf("process: %d %s", code, body)
	}
	var m map[string]any
	if err := json.Unmarshal([]byte(body), &m); err != nil {
		t.Fatal(err)
	}
	return m
}

func TestProcessSaysWhoItRunsAsAndWhoOwnsItsDirectory(t *testing.T) {
	dir := t.TempDir()
	srv, s := start(t, dir)
	p := process(t, srv.URL)
	if int(p["uid"].(float64)) != os.Getuid() || int(p["gid"].(float64)) != os.Getgid() {
		t.Errorf("uid and gid: %v %v, want %d %d", p["uid"], p["gid"], os.Getuid(), os.Getgid())
	}
	d := p["dir"].(map[string]any)
	if d["path"] != dir || int(d["uid"].(float64)) != os.Getuid() || d["writable"] != true {
		t.Errorf("the directory: %v", d)
	}
	info, _ := os.Stat(dir)
	if want := fmt.Sprintf("%04o", info.Mode().Perm()); d["mode"] != want {
		t.Errorf("mode: %v, want %s", d["mode"], want)
	}
	if id, _ := p["process"].(string); len(id) != 32 {
		t.Errorf("process: %v", p["process"])
	}
	// The probe leaves nothing in the directory.
	entries, _ := os.ReadDir(dir)
	for _, e := range entries {
		if strings.HasPrefix(e.Name(), ".writable-") {
			t.Errorf("left behind: %s", e.Name())
		}
	}
	// One process answers the same id every time, and a new start another.
	if again := process(t, srv.URL); again["process"] != p["process"] {
		t.Errorf("one process, two ids: %v, %v", p["process"], again["process"])
	}
	srv.Close()
	s.file.Close()
	next, _ := start(t, dir)
	if other := process(t, next.URL); other["process"] == p["process"] {
		t.Errorf("a new start kept the id %v", p["process"])
	}
}

func TestProcessSaysWhenItsDirectoryIsNotWritable(t *testing.T) {
	if os.Getuid() == 0 {
		t.Skip("root writes anywhere")
	}
	dir := t.TempDir()
	srv, _ := start(t, dir)
	if err := os.Chmod(dir, 0o555); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.Chmod(dir, 0o755) })
	d := process(t, srv.URL)["dir"].(map[string]any)
	if d["writable"] != false || d["mode"] != "0555" || d["error"] == nil {
		t.Errorf("the directory: %v", d)
	}
}

// The call path asks another agent through the door, with a placeholder for
// the egress gateway to replace and the session it names, and passes on the
// other's status and answer as its own body.
func TestCallAsksAnotherAgentThroughTheDoor(t *testing.T) {
	type seen struct{ method, path, auth, session, body string }
	var mu sync.Mutex
	var got []seen
	door := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		b, _ := io.ReadAll(r.Body)
		mu.Lock()
		got = append(got, seen{r.Method, r.URL.Path, r.Header.Get("Authorization"), r.Header.Get("Tenir-Session"), string(b)})
		mu.Unlock()
		if r.URL.Path == "/growth/notes/moved" {
			http.Redirect(w, r, "/growth/notes/elsewhere", http.StatusFound)
			return
		}
		w.WriteHeader(http.StatusForbidden)
		io.WriteString(w, "growth/relay is not among the callers of notes\n")
	}))
	defer door.Close()
	was, wasPath := callClient, callPath
	callClient, callPath = door.Client(), "/call/"
	t.Cleanup(func() { callClient, callPath = was, wasPath })
	srv, _ := start(t, t.TempDir())

	t.Setenv("NOTES_DOOR", door.URL+"/")
	if code, _ := do(t, "GET", srv.URL+"/call/growth/notes/notes", ""); code != 400 {
		t.Fatalf("no session: %d", code)
	}
	code, body := do(t, "POST", srv.URL+"/call/growth/notes/notes?session=s1", "from relay")
	if code != 200 {
		t.Fatalf("call: %d %s", code, body)
	}
	var answer struct {
		Status int    `json:"status"`
		Body   string `json:"body"`
	}
	if err := json.Unmarshal([]byte(body), &answer); err != nil {
		t.Fatal(err)
	}
	if answer.Status != 403 || answer.Body != "growth/relay is not among the callers of notes\n" {
		t.Errorf("the other's answer: %+v", answer)
	}
	want := seen{"POST", "/growth/notes/notes", "Bearer placeholder", "s1", "from relay"}
	if len(got) != 1 || got[0] != want {
		t.Errorf("the door got %+v, want %+v", got, want)
	}

	// DELETE goes on as it came, so a caller can end the session.
	code, body = do(t, "DELETE", srv.URL+"/call/growth/notes/_tenir/session?session=s1", "")
	if code != 200 || len(got) != 2 || got[1].method != "DELETE" || got[1].path != "/growth/notes/_tenir/session" {
		t.Errorf("a DELETE: %d %s; the door got %+v", code, body, got)
	}

	// A redirect is passed on, not followed.
	code, body = do(t, "GET", srv.URL+"/call/growth/notes/moved?session=s1", "")
	if code != 200 || !strings.Contains(body, `"status":302`) {
		t.Errorf("a redirect: %d %s", code, body)
	}
	if len(got) != 3 {
		t.Errorf("the call path followed a redirect: the door got %+v", got)
	}

	door.Close()
	if code, body := do(t, "GET", srv.URL+"/call/growth/notes/notes?session=s1", ""); code != 502 {
		t.Errorf("a door that does not answer: %d %s", code, body)
	}
}

// A build that names no call path has none.
func TestCallPathOnlyWhenBuiltWithIt(t *testing.T) {
	srv, _ := start(t, t.TempDir())
	if code, _ := do(t, "GET", srv.URL+"/call/growth/notes/notes?session=s1", ""); code != 404 {
		t.Errorf("a build without the call path answered %d", code)
	}
}
