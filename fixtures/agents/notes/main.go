// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// A sample agent for Tenir's tests: an HTTP server that keeps notes in a
// directory. It uses nothing outside Go's standard library, so it is one
// small static binary that starts in milliseconds even under a small CPU
// limit. See the README.
package main

import (
	"bufio"
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode/utf8"
)

const (
	maxNote     = 1 << 20 // bytes in one note
	maxNotes    = 10000   // notes the store holds: every start reads them all
	maxSlowSecs = 300
)

// exitPath is a path whose request ends the process at once, without an
// answer: set only by a build that asks for it (`-X main.exitPath=…`, the
// Dockerfile's EXIT_PATH), so that a test can make an agent's process die
// inside a sandbox that runs. Empty, as every other build leaves it, there
// is no such path.
var exitPath string

// answer503Path is a path whose request the agent answers 503 itself, with
// the very words Agent Substrate's router writes when an actor's process
// closes the connection without an answer: set only by a build that asks
// for it (`-X main.answer503Path=…`, the Dockerfile's ANSWER_503_PATH), so
// that a test can show an agent's own 503 of the router's shape counting
// for nothing. Empty, as every other build leaves it, there is no such path.
var answer503Path string

// answer503Body is what the agent answers on answer503Path: Envoy's words
// for a connection reset before the answer's headers, 95 bytes.
const answer503Body = "upstream connect error or disconnect/reset before headers. reset reason: connection termination"

// exit ends the process: os.Exit, or a test's stand-in.
var exit = os.Exit

// callPath is the prefix of a path that calls another agent through the
// door: set only by a build that asks for it (`-X main.callPath=…`, the
// Dockerfile's CALL_PATH, such as /call/), so that a test can show one
// agent calling another. Empty, as every other build leaves it, there is no
// such path: every caller of an agent that has it acts as that agent
// towards the agents it may reach.
var callPath string

// door is where an agent calls other agents: the address of Tenir's door on
// every platform. NOTES_DOOR replaces it, for a test.
const door = "https://agents.tenir-door.svc"

// maxCalled is the most of another agent's answer that the call path passes
// on.
const maxCalled = 1 << 20

// callClient calls other agents through the door: a test's stand-in, or a
// client that trusts what SSL_CERT_FILE names, which is the platform's trust
// bundle in an agent's sandbox. The call path follows no redirect, whatever
// client it is given.
var callClient = &http.Client{Timeout: 60 * time.Second}

var (
	// errFull is a store that holds maxNotes notes.
	errFull = errors.New("the store holds the most notes it takes")
	// errBroken is a store whose file could not be put back after a failed
	// write: what is on disk may no longer be what the notes say.
	errBroken = errors.New("the store's file is in an unknown state")
)

// notesFile is what the store needs of its file, so that a test can make a
// write or a sync fail on demand.
type notesFile interface {
	io.Writer
	Sync() error
	Truncate(size int64) error
	Close() error
}

// store is the notes directory. Two processes must not share one: nothing
// here locks it, and their notes would interleave and number each other's
// notes twice.
type store struct {
	dir string

	mu     sync.Mutex
	file   notesFile
	size   int64 // the file's length: the good part, and what add has kept since
	notes  []string
	broken bool

	id     string
	starts int
	began  time.Time
	// process is chosen at this process's start and kept nowhere, so two
	// answers that carry the same one came from one process.
	process string
}

// openStore starts a process against dir: it makes the directory, reads the
// notes a previous process left, drops a last line that was torn, reads or
// makes the id, and counts this start.
func openStore(dir string) (*store, error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	s := &store{dir: dir, began: time.Now()}
	var p [16]byte
	if _, err := rand.Read(p[:]); err != nil {
		return nil, err
	}
	s.process = hex.EncodeToString(p[:])

	notes, good, err := readNotes(filepath.Join(dir, "notes.jsonl"))
	if err != nil {
		return nil, err
	}
	s.notes = notes
	f, err := os.OpenFile(filepath.Join(dir, "notes.jsonl"), os.O_WRONLY|os.O_APPEND|os.O_CREATE, 0o644)
	if err != nil {
		return nil, err
	}
	// A torn last line is cut off, so that the next note does not join it.
	if err := f.Truncate(good); err != nil {
		f.Close()
		return nil, err
	}
	if err := f.Sync(); err != nil {
		f.Close()
		return nil, err
	}
	s.file = f
	s.size = good

	if raw, err := os.ReadFile(filepath.Join(dir, "id")); err == nil && len(strings.TrimSpace(string(raw))) == 32 {
		s.id = strings.TrimSpace(string(raw))
	} else {
		var b [16]byte
		if _, err := rand.Read(b[:]); err != nil {
			return nil, err
		}
		s.id = hex.EncodeToString(b[:])
		if err := replaceFile(filepath.Join(dir, "id"), []byte(s.id+"\n")); err != nil {
			return nil, err
		}
	}

	if raw, err := os.ReadFile(filepath.Join(dir, "starts")); err == nil {
		s.starts, _ = strconv.Atoi(strings.TrimSpace(string(raw)))
	}
	s.starts++
	if err := replaceFile(filepath.Join(dir, "starts"), []byte(strconv.Itoa(s.starts)+"\n")); err != nil {
		return nil, err
	}
	return s, nil
}

// readNotes returns the notes of the file and the length of its good part:
// every line that ends in a newline and holds a JSON string. The first line
// that does not ends the good part, and what follows it is not read.
func readNotes(path string) ([]string, int64, error) {
	f, err := os.Open(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil, 0, nil
	}
	if err != nil {
		return nil, 0, err
	}
	defer f.Close()
	var notes []string
	var good int64
	r := bufio.NewReader(f)
	for {
		line, err := r.ReadBytes('\n')
		if err != nil { // io.EOF with or without a partial line, or a read error
			if errors.Is(err, io.EOF) {
				return notes, good, nil
			}
			return nil, 0, err
		}
		var note string
		if json.Unmarshal(line, &note) != nil {
			return notes, good, nil
		}
		notes = append(notes, note)
		good += int64(len(line))
	}
}

// replaceFile writes a small file whole or not at all, and makes it
// durable.
func replaceFile(path string, data []byte) error {
	tmp := path + ".tmp"
	f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o644)
	if err != nil {
		return err
	}
	if _, err := f.Write(data); err != nil {
		f.Close()
		return err
	}
	if err := f.Sync(); err != nil {
		f.Close()
		return err
	}
	if err := f.Close(); err != nil {
		return err
	}
	if err := os.Rename(tmp, path); err != nil {
		return err
	}
	return syncDir(filepath.Dir(path))
}

func syncDir(dir string) error {
	d, err := os.Open(dir)
	if err != nil {
		return err
	}
	defer d.Close()
	return d.Sync()
}

// add appends a note, durably, and returns its number (the first is 1). A
// write or a sync that fails leaves nothing behind: the file is cut back to
// the length it had, so that no torn line is there for the next note to join,
// and a line that reached the disk is not there while the notes in memory
// lack it. When the file cannot be cut back, the store is broken, and every
// later add answers errBroken.
func (s *store) add(note string) (int, error) {
	line, err := json.Marshal(note)
	if err != nil {
		return 0, err
	}
	line = append(line, '\n')
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.broken {
		return 0, errBroken
	}
	if len(s.notes) >= maxNotes {
		return 0, errFull
	}
	err = writeSynced(s.file, line)
	if err != nil {
		if terr := s.file.Truncate(s.size); terr != nil {
			s.broken = true
			log.Printf("the store is broken: a note was not kept (%v) and the file was not cut back (%v)", err, terr)
		}
		return 0, err
	}
	s.size += int64(len(line))
	s.notes = append(s.notes, note)
	return len(s.notes), nil
}

func writeSynced(f notesFile, line []byte) error {
	if _, err := f.Write(line); err != nil {
		return err
	}
	return f.Sync()
}

// healthy is false once the store is broken.
func (s *store) healthy() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return !s.broken
}

func (s *store) all() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]string{}, s.notes...)
}

func (s *store) get(n int) (string, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if n < 1 || n > len(s.notes) {
		return "", false
	}
	return s.notes[n-1], true
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	json.NewEncoder(w).Encode(v)
}

func methods(w http.ResponseWriter, r *http.Request, allowed ...string) bool {
	for _, m := range allowed {
		if r.Method == m {
			return true
		}
	}
	w.Header().Set("Allow", strings.Join(allowed, ", "))
	http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
	return false
}

// self is what the process says of itself: the id chosen at its start, the
// user and group it runs as, and its kept directory's owner and mode, and
// whether it can make a file there.
func (s *store) self() map[string]any {
	dir := map[string]any{"path": s.dir}
	if info, err := os.Stat(s.dir); err != nil {
		dir["error"] = err.Error()
	} else {
		dir["mode"] = fmt.Sprintf("%04o", info.Mode().Perm())
		if st, ok := info.Sys().(*syscall.Stat_t); ok {
			dir["uid"] = st.Uid
			dir["gid"] = st.Gid
		}
	}
	dir["writable"] = true
	if f, err := os.CreateTemp(s.dir, ".writable-*"); err != nil {
		dir["writable"] = false
		dir["error"] = err.Error()
	} else {
		f.Close()
		os.Remove(f.Name())
	}
	return map[string]any{
		"process": s.process,
		"uid":     os.Getuid(),
		"gid":     os.Getgid(),
		"dir":     dir,
	}
}

// handler answers the paths of the README. It reads nothing from a
// request's headers.
func (s *store) handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("/healthz", func(w http.ResponseWriter, r *http.Request) {
		if methods(w, r, "GET") {
			if !s.healthy() {
				http.Error(w, "the notes file is in an unknown state", http.StatusServiceUnavailable)
				return
			}
			fmt.Fprintln(w, "ok")
		}
	})
	mux.HandleFunc("/notes", func(w http.ResponseWriter, r *http.Request) {
		switch r.Method {
		case http.MethodPost:
			body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxNote))
			if err != nil {
				http.Error(w, "the note is too large or unreadable", http.StatusRequestEntityTooLarge)
				return
			}
			if !utf8.Valid(body) {
				http.Error(w, "a note is text", http.StatusBadRequest)
				return
			}
			n, err := s.add(string(body))
			switch {
			case errors.Is(err, errFull):
				http.Error(w, fmt.Sprintf("the store holds %d notes, the most it takes", maxNotes), http.StatusInsufficientStorage)
				return
			case errors.Is(err, errBroken):
				http.Error(w, "the notes file is in an unknown state: no note is taken", http.StatusServiceUnavailable)
				return
			case err != nil:
				log.Printf("a note was not kept: %v", err)
				http.Error(w, "the note was not kept", http.StatusInternalServerError)
				return
			}
			writeJSON(w, http.StatusCreated, map[string]int{"n": n})
		case http.MethodGet:
			writeJSON(w, http.StatusOK, s.all())
		default:
			methods(w, r, "GET", "POST")
		}
	})
	mux.HandleFunc("/notes/", func(w http.ResponseWriter, r *http.Request) {
		if !methods(w, r, "GET") {
			return
		}
		n, err := strconv.Atoi(strings.TrimPrefix(r.URL.Path, "/notes/"))
		if err != nil {
			http.NotFound(w, r)
			return
		}
		note, ok := s.get(n)
		if !ok {
			http.NotFound(w, r)
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"n": n, "note": note})
	})
	mux.HandleFunc("/whoami", func(w http.ResponseWriter, r *http.Request) {
		if !methods(w, r, "GET") {
			return
		}
		host, _ := os.Hostname()
		writeJSON(w, http.StatusOK, map[string]any{
			"id":             s.id,
			"starts":         s.starts,
			"uptime_seconds": time.Since(s.began).Seconds(),
			"hostname":       host,
		})
	})
	mux.HandleFunc("/process", func(w http.ResponseWriter, r *http.Request) {
		if methods(w, r, "GET") {
			writeJSON(w, http.StatusOK, s.self())
		}
	})
	mux.HandleFunc("/slow", func(w http.ResponseWriter, r *http.Request) {
		if !methods(w, r, "GET") {
			return
		}
		secs, err := strconv.Atoi(r.URL.Query().Get("seconds"))
		if err != nil || secs < 0 {
			http.Error(w, "seconds is a whole number", http.StatusBadRequest)
			return
		}
		secs = min(secs, maxSlowSecs)
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		w.WriteHeader(http.StatusOK)
		flush := func() {
			if f, ok := w.(http.Flusher); ok {
				f.Flush()
			}
		}
		flush()
		for i := 1; i <= secs; i++ {
			select {
			case <-r.Context().Done():
				return
			case <-time.After(time.Second):
			}
			fmt.Fprintf(w, "second %d of %d\n", i, secs)
			flush()
		}
	})
	if callPath != "" {
		mux.HandleFunc(callPath, call)
	}
	if exitPath != "" {
		mux.HandleFunc(exitPath, func(w http.ResponseWriter, r *http.Request) {
			log.Printf("notes ends its process, as a request to %s asks", exitPath)
			exit(3)
		})
	}
	if answer503Path != "" {
		mux.HandleFunc(answer503Path, func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "text/plain; charset=utf-8")
			w.WriteHeader(http.StatusServiceUnavailable)
			io.WriteString(w, answer503Body)
		})
	}
	// Anything else is a 404 for GET and POST, and a 405 for other methods.
	// The call path takes DELETE too, which ends the session it names on
	// the other agent.
	root := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		called := callPath != "" && strings.HasPrefix(r.URL.Path, callPath)
		if r.Method != http.MethodGet && r.Method != http.MethodPost && !called {
			methods(w, r, "GET", "POST")
			return
		}
		mux.ServeHTTP(w, r)
	})
	return root
}

// call is the call path: `<callPath><team>/<agent>/<path>?session=<name>` asks
// the agent <team>/<agent> for <path>, with the same method (and body, for a
// POST), through the door, in the session <name>. It sends `Authorization`
// with a placeholder, which the platform's egress gateway replaces with a
// token that names this agent's session; it holds no credential itself. It
// answers 200 with `{"status":<the other's status>,"body":"<its answer>"}`,
// so that its own answer is never mistaken for the other's, and 502 with
// `{"error"}` when the call fails before any answer.
func call(w http.ResponseWriter, r *http.Request) {
	if !methods(w, r, "GET", "POST", "DELETE") {
		return
	}
	session := r.URL.Query().Get("session")
	if session == "" {
		http.Error(w, "name the session to call in: ?session=<name>", http.StatusBadRequest)
		return
	}
	var body io.Reader
	if r.Method == http.MethodPost {
		sent, err := io.ReadAll(io.LimitReader(r.Body, maxNote+1))
		if err != nil || len(sent) > maxNote {
			http.Error(w, "a body of at most 1 MiB", http.StatusRequestEntityTooLarge)
			return
		}
		body = bytes.NewReader(sent)
	}
	to := strings.TrimSuffix(env("NOTES_DOOR", door), "/") + "/" + strings.TrimPrefix(r.URL.EscapedPath(), callPath)
	req, err := http.NewRequestWithContext(r.Context(), r.Method, to, body)
	if err != nil {
		writeJSON(w, http.StatusBadGateway, map[string]string{"error": err.Error()})
		return
	}
	req.Header.Set("Authorization", "Bearer placeholder")
	req.Header.Set("Tenir-Session", session)
	client := *callClient
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	resp, err := client.Do(req)
	if err != nil {
		writeJSON(w, http.StatusBadGateway, map[string]string{"error": err.Error()})
		return
	}
	defer resp.Body.Close()
	got, err := io.ReadAll(io.LimitReader(resp.Body, maxCalled))
	if err != nil {
		writeJSON(w, http.StatusBadGateway, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"status": resp.StatusCode, "body": string(got)})
}

// healthcheck is the image's HEALTHCHECK: the image has no shell and no
// curl. It asks the ready path, which the image's command names as a path or
// as an address on this machine, such as http://localhost/healthz, whose path
// it takes: the agent listens on port.
func healthcheck(port, path string) int {
	if u, err := url.Parse(path); err == nil && u.Scheme != "" {
		path = u.EscapedPath()
		if path == "" {
			path = "/"
		}
	}
	c := http.Client{Timeout: 3 * time.Second}
	resp, err := c.Get("http://127.0.0.1:" + port + path)
	if err != nil {
		return 1
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return 1
	}
	return 0
}

func env(name, fallback string) string {
	if v := os.Getenv(name); v != "" {
		return v
	}
	return fallback
}

// serve listens on addr, then takes requests until the listener closes. ready
// gets the address once the listener is open.
func serve(dir, addr string, ready func(net.Addr)) error {
	s, err := openStore(dir)
	if err != nil {
		return err
	}
	ln, err := net.Listen("tcp", addr)
	if err != nil {
		return err
	}
	if ready != nil {
		ready(ln.Addr())
	}
	srv := &http.Server{Handler: s.handler(), ReadHeaderTimeout: 10 * time.Second}
	return srv.Serve(ln)
}

func main() {
	port := env("PORT", "80")
	// `--port N` fixes the port whatever PORT says. The suite builds an
	// agent that Tenir's trial refuses from it: one that listens elsewhere
	// than on the port Agent Substrate sends requests to.
	if len(os.Args) > 2 && os.Args[1] == "--port" {
		port = os.Args[2]
	}
	if len(os.Args) > 1 && os.Args[1] == "healthcheck" {
		path := "/healthz"
		if len(os.Args) > 2 {
			path = os.Args[2]
		}
		os.Exit(healthcheck(port, path))
	}
	dir := env("NOTES_DIR", "/data")
	if err := serve(dir, ":"+port, func(a net.Addr) {
		log.Printf("notes serves http on %s, keeps its notes in %s", a, dir)
	}); err != nil {
		log.Fatal(err)
	}
}
