// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// The door in front of models, tried without a cluster: Envoy, the image of
// packs/model-door/pack.yaml, on the files that Tenir renders for the packs
// fixture with models, between callers and stand-ins for the routers and the
// pods of three versions. CI's job `door` runs it:
//
//	go run ./models --root ../../..
//
// Each case says what must hold. The cases named `without …` take one setting
// out of the files and say what then goes wrong, so that a case that would
// pass without the setting it is there for fails here. The cases of
// workloads.go run on the files of a platform where a task names a model.
//
// With --envoy <path> it runs that Envoy instead of the image, outside a
// container, on this machine's own address: the names of the cluster, the
// container's memory and the files byte for byte are then not tried.
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	typev3 "github.com/envoyproxy/go-control-plane/envoy/type/v3"
)

const (
	promptCanary = "PROMPT-CANARY"
	classCanary  = "CLASS-CANARY"
	queryCanary  = "QUERY-CANARY"
	assistant    = "/support/support-assistant"
	chatPath     = assistant + "/v1/chat/completions"
)

var failures int

func check(ok bool, what string, args ...any) {
	word := "ok"
	if !ok {
		word = "FAILED"
		failures++
	}
	// A pod's answer holds the prompt it was sent, and a line of half a
	// megabyte holds up the log of the job for minutes.
	fmt.Printf("%s: %.2000s\n", word, fmt.Sprintf(what, args...))
}

type call struct {
	path, token string
	// The name of the door that is called: the first one, if none is given.
	host    string
	headers map[string]string
	client  *http.Client
	method  string
	within  time.Duration
	// How many bytes the prompt has besides its own words.
	long int
}

type answer struct {
	code    int
	header  http.Header
	body    string
	err     error
	reached reached
	took    time.Duration
	serial  string // of the certificate the door showed
}

// refusal is what an OpenAI client reads.
type refusal struct {
	Error *struct {
		Message, Type, Code string
		Param               any
	}
}

func (a answer) refusal() refusal {
	var r refusal
	_ = json.Unmarshal([]byte(a.body), &r)
	return r
}

func (w *world) send(c call) answer {
	if c.method == "" {
		c.method = http.MethodPost
	}
	if c.client == nil {
		c.client = w.client
	}
	if c.within == 0 {
		c.within = 20 * time.Second
	}
	ctx, cancel := context.WithTimeout(context.Background(), c.within)
	defer cancel()
	var body io.Reader
	if c.method == http.MethodPost {
		body = strings.NewReader(`{"messages":[{"role":"user","content":"` + promptCanary + strings.Repeat("a", c.long) + `"}]}`)
	}
	if c.host == "" {
		c.host = doorHost
	}
	req, err := http.NewRequestWithContext(ctx, c.method, "https://"+c.host+c.path, body)
	if err != nil {
		return answer{err: err}
	}
	if body != nil {
		req.Header.Set("content-type", "application/json")
	}
	if c.token != "" {
		req.Header.Set("authorization", "Bearer "+c.token)
	}
	for name, value := range c.headers {
		req.Header.Set(name, value)
	}
	began := time.Now()
	res, err := c.client.Do(req)
	if err != nil {
		return answer{err: err, took: time.Since(began)}
	}
	defer res.Body.Close()
	text, err := io.ReadAll(res.Body)
	a := answer{code: res.StatusCode, header: res.Header, body: string(text), err: err, took: time.Since(began)}
	if res.TLS != nil && len(res.TLS.PeerCertificates) > 0 {
		a.serial = res.TLS.PeerCertificates[0].SerialNumber.String()
	}
	_ = json.Unmarshal(text, &a.reached)
	return a
}

// refused checks one refusal: its status, its code, and words it must hold.
func refused(what string, a answer, code int, kind string, words ...string) {
	r := a.refusal()
	ok := a.err == nil && a.code == code && r.Error != nil && r.Error.Code == kind && r.Error.Type != "" && r.Error.Param == nil &&
		strings.HasPrefix(a.header.Get("content-type"), "application/json")
	for _, word := range words {
		ok = ok && r.Error != nil && strings.Contains(r.Error.Message, word)
	}
	check(ok, "%s: %d %s (%v)", what, a.code, strings.TrimSpace(a.body), a.err)
}

// streamsToRouters is how many streams the door opened to the routers.
func (w *world) streamsToRouters() int64 {
	var all int64
	for _, v := range w.versions {
		all += v.router.streams.Load()
	}
	return all
}

// atTheDoor sends a call that the door answers by itself, and checks that
// answer and that no router heard of it.
func (w *world) atTheDoor(what string, c call, code int, kind string, words ...string) {
	before := w.streamsToRouters()
	refused(what, w.send(c), code, kind, words...)
	w.unheard(what, before)
}

func (w *world) unheard(what string, before int64) {
	// The door holds its reply until a stream that opened is answered, so the
	// count is there by now. The pause is for a stream that fails.
	time.Sleep(50 * time.Millisecond)
	opened := w.streamsToRouters() - before
	check(opened == 0, "%s: no router hears of it: %d streams", what, opened)
}

// longPrompt is how many bytes about 100,000 tokens are.
const longPrompt = 500_000

// atOnce is how many requests are on their way at a time.
const atOnce = 8

// many sends n requests, so many at a time.
func (w *world) many(n int, c call) []answer {
	answers := make([]answer, n)
	var wait sync.WaitGroup
	turns := make(chan struct{}, atOnce)
	for i := range n {
		wait.Add(1)
		turns <- struct{}{}
		go func() {
			defer wait.Done()
			answers[i] = w.send(c)
			<-turns
		}()
	}
	wait.Wait()
	return answers
}

func tally(answers []answer, by func(answer) string) map[string]int {
	found := map[string]int{}
	for _, a := range answers {
		found[by(a)]++
	}
	return found
}

func byPod(a answer) string {
	if a.code != http.StatusOK {
		return fmt.Sprintf("%d", a.code)
	}
	return a.reached.Version + "/" + a.reached.Pod
}

func byVersion(a answer) string {
	version, _, _ := strings.Cut(byPod(a), "/")
	return version
}

func eventually(within time.Duration, holds func() bool) (time.Duration, bool) {
	began := time.Now()
	for time.Since(began) < within {
		if holds() {
			return time.Since(began), true
		}
		time.Sleep(50 * time.Millisecond)
	}
	return time.Since(began), false
}

func main() {
	root := flag.String("root", ".", "the repository")
	native := flag.String("envoy", "", "an Envoy to run instead of the image")
	out := flag.String("out", "", "where Envoy's logs go")
	only := flag.String("only", "", "run only the variants whose name matches")
	flag.Parse()
	if err := run(*root, *native, *out, *only); err != nil {
		fmt.Println("FAILED:", err)
		os.Exit(1)
	}
	if failures > 0 {
		fmt.Printf("%d of the cases failed\n", failures)
		os.Exit(1)
	}
	fmt.Println("every case held")
}

func run(root, native, out, only string) error {
	door, err := readSnapshot(filepath.Join(root, "crates/tenir-packs/tests/snapshots/models__the_door_in_front_of_models.snap"))
	if err != nil {
		return err
	}
	dir, err := os.MkdirTemp("", "models-door-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(dir)
	// Envoy's user in the container is not this one.
	if err := os.Chmod(dir, 0o755); err != nil {
		return err
	}
	if out == "" {
		out = dir
	}
	if err := os.MkdirAll(out, 0o755); err != nil {
		return err
	}
	w, err := newWorld(door, dir, out, native)
	if err != nil {
		return err
	}
	fmt.Println("image", door.image)
	matches := regexp.MustCompile(only)
	if matches.MatchString("as rendered") {
		f, err := w.files()
		if err != nil {
			return err
		}
		e, err := w.start("as-rendered", f)
		if err != nil {
			return err
		}
		w.asRendered(e, f)
		e.stop()
		w.logs(e)
	}
	for _, v := range w.variants() {
		if !matches.MatchString(v.name) {
			continue
		}
		f, err := w.files()
		if err != nil {
			return err
		}
		v.change(f)
		if v.before != nil {
			v.before()
		}
		e, err := w.start(strings.ReplaceAll(v.name, " ", "-"), f)
		if err != nil {
			return fmt.Errorf("%s: %w", v.name, err)
		}
		v.holds(v.name)
		e.stop()
	}
	return w.calledByWorkloads(root, matches)
}

func (w *world) asRendered(e *envoy, f *files) {
	older, newer, triage := w.versions[0], w.versions[1], w.versions[2]
	caller := w.pod("support-apps", "assistant")
	chat := call{path: chatPath, token: caller, headers: map[string]string{"tenir-class": "chat"}}

	// Settled: each router has answered its first health check.
	_, up := eventually(10*time.Second, func() bool {
		before := older.router.count() + newer.router.count()
		return w.send(chat).code == http.StatusOK && older.router.count()+newer.router.count() > before
	})
	check(up, "a request is answered, and a router is asked about it")

	// The status listener.
	code, _ := w.status("/routes/" + f.version)
	check(code == 200, "status: the routes of %s are held (%d)", f.version, code)
	code, _ = w.status("/routes/another")
	check(code == 404, "status: no other version is (%d)", code)
	code, body := w.status("/loaded")
	check(code == 200 && strings.Contains(body, `cluster_manager.cds.version_text: "`+f.version+`"`), "status: the clusters file was applied whole: %s", strings.TrimSpace(body))
	code, body = w.status("/keys/pod")
	check(code == 200 && strings.Contains(body, `"kid":"one"`), "status: the API server's keys can be fetched (%d)", code)
	for _, path := range []string{"/stats", "/config_dump", "/loaded?filter=x", chatPath} {
		code, _ = w.status(path)
		check(code == 404, "status: %s is not served (%d)", path, code)
	}
	a := w.send(call{path: "/loaded", token: caller, method: http.MethodGet, headers: map[string]string{"tenir-door-status": "status"}})
	refused("a caller cannot reach the status routes", a, 404, "model_not_found")

	// What passes, and what reaches the router and the pod.
	for _, client := range []*http.Client{w.client, w.client2} {
		a = w.send(call{path: chatPath + "?q=" + queryCanary, token: caller, client: client, headers: map[string]string{
			"tenir-class": "chat", "cookie": "a=b", "x-request-id": "mine", "x-forwarded-for": "10.0.0.1", "x-envoy-retry-on": "5xx",
			"x-llm-d-inference-objective": "forged", "x-gateway-inference-objective": "forged",
			"x-gateway-destination-endpoint": "127.0.0.1:1", "x-prefiller-host-port": "127.0.0.1:1",
			"x-slo-ttft-ms": "1", "x-session-token": "forged", "x-data-parallel-host-port": "127.0.0.1:1",
			"prefer": "if-available", "epp-profile": "decode", "endpoint-load-metrics-format": "json", "x-session-id": "forged", "x-of-a-later-router": "forged",
		}})
		h := a.reached.Headers
		v := w.versionOf(a)
		check(a.code == 200 && strings.HasPrefix(a.reached.Path, "/v1/chat/completions"), "a chat completion reaches a pod at its own path: %d %s", a.code, a.reached.Path)
		if v == nil {
			continue
		}
		objective := v.name() + "-chat"
		check(h["x-llm-d-inference-objective"] == objective && v.router.last().headers["x-llm-d-inference-objective"] == objective,
			"the pod and the router of version %s read the objective %s: %q, %q", v.id, objective, h["x-llm-d-inference-objective"], v.router.last().headers["x-llm-d-inference-objective"])
		check(h["x-gateway-destination-endpoint"] == v.router.pick, "the router's choice stands, not the caller's: %s", h["x-gateway-destination-endpoint"])
		dropped := true
		for _, name := range []string{"authorization", "cookie", "x-envoy-retry-on", "x-gateway-inference-objective", "x-prefiller-host-port", "x-slo-ttft-ms", "x-session-token", "x-data-parallel-host-port", "endpoint-load-metrics-format"} {
			_, there := h[name]
			_, asked := v.router.last().headers[name]
			if there || asked {
				dropped = false
				fmt.Println("  reached the pod or the router:", name)
			}
		}
		check(dropped && h["x-request-id"] != "mine" && !strings.Contains(h["x-forwarded-for"], "10.0.0.1"), "no steering header, credential or address of the caller's own passes: x-request-id %s, x-forwarded-for %s", h["x-request-id"], h["x-forwarded-for"])
		var shown []string
		for name := range v.router.last().headers {
			shown = append(shown, name)
		}
		slices.Sort(shown)
		check(slices.Equal(shown, []string{":method", ":path", "content-length", "content-type", "x-llm-d-inference-objective", "x-request-id"}),
			"the router is shown what it needs and nothing else a caller sent: %v", shown)
		check(strings.Contains(a.reached.Body, promptCanary) && strings.Contains(v.router.last().body, promptCanary), "the prompt reaches both whole")
		leaked := ""
		for name := range a.header {
			name = strings.ToLower(name)
			if strings.HasPrefix(name, "x-gateway-") || strings.HasPrefix(name, "x-envoy-") || name == "x-went-into-resp-headers" {
				leaked += " " + name
			}
		}
		check(leaked == "", "the answer names no pod and no router:%s", leaked)
	}
	a = w.send(call{path: assistant + "/v1/completions", token: caller})
	check(a.code == 200 && a.reached.Path == "/v1/completions", "a completion passes: %d", a.code)
	_, marked := a.reached.Headers["x-llm-d-inference-objective"]
	check(!marked, "a request that names no class has no objective")
	before := older.router.count() + newer.router.count()
	a = w.send(call{path: assistant + "/v1/models", token: caller, method: http.MethodGet})
	check(a.code == 200 && a.reached.Path == "/v1/models" && older.router.count()+newer.router.count() == before, "the list of models comes from a pod, and no router is asked: %d", a.code)
	a = w.send(call{path: chatPath, token: w.pod("helpdesk", "portal")})
	check(a.code == 200, "another caller of the model passes: %d", a.code)

	// A class the model does not have.
	unknown := func() int { return w.counter("support/support-assistant/unknown") }
	was := unknown()
	a = w.send(call{path: chatPath, token: caller, headers: map[string]string{"tenir-class": classCanary}})
	_, marked = a.reached.Headers["x-llm-d-inference-objective"]
	check(a.code == 200 && !marked, "a class the model does not have passes, with no objective: %d", a.code)
	check(unknown() == was+1, "and is counted apart: %d, then %d", was, unknown())

	// The router changes a header that the routes are told apart by.
	w.routers(func(r *router) { r.reclass = "another" })
	was = unknown()
	a = w.send(chat)
	check(a.code == 200 && unknown() == was, "what a router changes in a request does not change its route: %d, then %d", was, unknown())
	w.routers(func(r *router) { r.reclass = "" })

	// Tokens.
	sub := "system:serviceaccount:support-apps:assistant"
	w.atTheDoor("no token", call{path: chatPath}, 401, "invalid_token", audience)
	w.atTheDoor("not a token", call{path: chatPath, token: "nonsense"}, 401, "invalid_token", "Authorization: Bearer")
	w.atTheDoor("a token that ended", call{path: chatPath, token: w.token(w.key, sub, audience, -time.Minute*5)}, 401, "invalid_token")
	w.atTheDoor("a token for another audience", call{path: chatPath, token: w.token(w.key, sub, "https://kubernetes.default.svc", time.Hour)}, 401, "invalid_token", audience)
	w.atTheDoor("a token somebody else signed", call{path: chatPath, token: w.token(w.stranger, sub, audience, time.Hour)}, 401, "invalid_token")
	w.atTheDoor("a token in the query", call{path: chatPath + "?access_token=" + caller}, 401, "invalid_token")

	// Callers.
	w.atTheDoor("a caller the model does not name", call{path: chatPath, token: w.pod("elsewhere", "batch-job")}, 403, "caller_not_allowed",
		"system:serviceaccount:elsewhere:batch-job", "Ask the team support")
	// Its prompt is longer than a stream's window, so the reply comes before
	// all of it was sent.
	w.atTheDoor("the same, with a long prompt", call{path: chatPath, token: w.pod("elsewhere", "batch-job"), client: w.client2, long: longPrompt}, 403, "caller_not_allowed")
	w.atTheDoor("the same account of another namespace", call{path: chatPath, token: w.pod("helpdesk", "assistant")}, 403, "caller_not_allowed")
	w.atTheDoor("the same, for the list of models", call{path: assistant + "/v1/models", token: w.pod("elsewhere", "batch-job"), method: http.MethodGet}, 403, "caller_not_allowed")

	// One that the model dropped reads the same, and nothing of the model's,
	// at a model that serves nobody yet and on a path that is not there too.
	nightly := w.pod("batch-apps", "nightly")
	for _, path := range []string{chatPath, assistant + "/v1/embeddings", "/support/triage/v1/chat/completions"} {
		w.atTheDoor("a former caller, "+path, call{path: path, token: nightly}, 403, "caller_not_allowed",
			"system:serviceaccount:batch-apps:nightly", "Ask the team support to add you")
	}

	// Models and paths that are not there.
	w.atTheDoor("a model nobody knows", call{path: "/support/nothing/v1/chat/completions", token: caller}, 404, "model_not_found", "the name is wrong, or the model was retired")
	writer := w.pod("drafts-apps", "writer")
	for _, path := range []string{"/support/drafts/v1/chat/completions", "/support/drafts/v1/models?x=y", "/support/drafts", "/support/drafts@5e4673b0/v1/chat/completions"} {
		w.atTheDoor("a model that was retired, "+path, call{path: path, token: writer}, 404, "model_retired", "support/drafts was retired on 2026-12-20", "ask the team support")
	}
	w.atTheDoor("a retired model, without a token", call{path: "/support/drafts/v1/chat/completions"}, 401, "invalid_token")
	w.atTheDoor("another model whose name begins as a retired one's", call{path: "/support/drafts-2/v1/chat/completions", token: writer}, 404, "model_not_found")
	w.atTheDoor("a caller of a retired model, at one that serves", call{path: chatPath, token: writer}, 403, "caller_not_allowed")
	w.atTheDoor("a model still being proven", call{path: "/support/triage/v1/chat/completions", token: caller}, 404, "model_being_proven", "still being proven")
	for _, path := range []string{"/v1/embeddings", "/metrics", "/tokenize", "/v1/chat/completions/x", "/v1/load_lora_adapter", "", "/v1/../metrics"} {
		w.atTheDoor("another path of the server, "+path, call{path: assistant + path, token: caller}, 404, "unknown_path", "/v1/chat/completions")
	}
	w.atTheDoor("an escaped slash", call{path: assistant + "/v1%2Fchat/completions", token: caller}, 400, "request_refused", "no escaped slash")
	w.atTheDoor("an upgrade to another protocol", call{path: chatPath, token: caller, headers: map[string]string{"connection": "upgrade", "upgrade": "websocket"}},
		403, "request_refused", "no Upgrade header")
	opened := w.streamsToRouters()
	// Envoy closes the connection as it answers, which may reach the caller first.
	a = w.send(call{path: chatPath, token: caller, headers: map[string]string{"x-large": strings.Repeat("a", 100_000)}})
	check(a.code == http.StatusRequestHeaderFieldsTooLarge || a.err != nil, "headers that are too large are refused: %d (%v)", a.code, a.err)
	w.unheard("headers that are too large", opened)

	// The proof's path.
	proof := w.pod("tenir-models-support", "tenir-proof")
	proven := "/support/triage@" + triage.id + "/v1/chat/completions"
	a = w.send(call{path: proven, token: proof, headers: map[string]string{"tenir-class": "chat"}})
	check(a.code == 200 && a.reached.Version == triage.id && a.reached.Path == "/v1/chat/completions" && a.reached.Headers["x-llm-d-inference-objective"] == "triage-9667cf89-chat",
		"the proof reaches the version being proven: %d %s", a.code, a.reached.Version)
	w.atTheDoor("a caller of the model on the proof's path", call{path: proven, token: caller}, 403, "caller_not_allowed", "Only the proof of version 9667cf89", "/support/triage/v1")
	w.atTheDoor("the proof on the callers' path", call{path: chatPath, token: proof}, 403, "caller_not_allowed")
	w.atTheDoor("a proof's path of a version that serves", call{path: assistant + "@" + newer.id + "/v1/chat/completions", token: proof}, 404, "model_not_found")

	// The split, and the router of the version that answers.
	olderBefore, newerBefore := older.router.count(), newer.router.count()
	answers := w.many(500, chat)
	split := tally(answers, byVersion)
	// 100 expected of 500, and a deviation of 9.
	check(split[older.id] >= 60 && split[older.id] <= 140 && split[older.id]+split[newer.id] == 500, "500 requests split 20 to 80 by weight: %v", split)
	check(older.router.count()-olderBefore == split[older.id] && newer.router.count()-newerBefore == split[newer.id],
		"each version's router is asked about its own requests: %d and %d", older.router.count()-olderBefore, newer.router.count()-newerBefore)
	pods := tally(answers, byPod)
	check(pods[older.id+"/pod-0"]+pods[newer.id+"/pod-0"] == 500, "every one goes to the pod its router chose: %v", pods)

	// A pod that takes no connection.
	older.pods[0].stop()
	newer.pods[0].stop()
	// The connections it had are closed, and Envoy has seen it.
	time.Sleep(500 * time.Millisecond)
	// Enough of them that a door which now and then picks the same pod again
	// does not pass.
	pods = tally(w.many(400, chat), byPod)
	check(pods[older.id+"/pod-1"]+pods[newer.id+"/pod-1"] == 400, "a chosen pod that takes no connection: another one answers: %v", pods)
	// A prompt of about 100,000 tokens, longer than a stream's window.
	for _, client := range []*http.Client{w.client, w.client2} {
		long := chat
		long.client, long.long = client, longPrompt
		answers := w.many(20, long)
		whole := 0
		for _, a := range answers {
			if a.code == 200 && len(a.reached.Body) > longPrompt {
				whole++
			}
		}
		check(whole == 20, "a long prompt goes to another pod too, and arrives whole: %d of 20, %v", whole, tally(answers, byPod))
	}
	older.pods[1].stop()
	newer.pods[1].stop()
	heard := older.router.heard.Load() + newer.router.heard.Load()
	a = w.send(chat)
	refused("no pod takes a connection", a, 503, "no_pod_ready", "Send the request again")
	check(older.router.heard.Load()+newer.router.heard.Load() == heard+1, "and the router that was asked about it hears how it ended")
	check(a.header.Get("retry-after") == "5", "and it says when to come back: %q", a.header.Get("retry-after"))
	for _, p := range append(older.pods, newer.pods...) {
		if err := p.start(); err != nil {
			check(false, "a pod comes back: %v", err)
		}
	}

	// No pod is ready: its Service names none.
	w.noPods(e, f)

	// Long waits and long answers.
	w.routers(func(r *router) { r.hold = 12 * time.Second })
	a = w.send(chat)
	check(a.code == 200 && a.took > 12*time.Second, "a request may wait its turn at the router for 12 s: %d after %s", a.code, a.took.Round(time.Second))
	w.routers(func(r *router) { r.hold = 0 })
	a = w.send(call{path: chatPath, token: caller, headers: map[string]string{"x-test-pod": "silent"}})
	check(a.code == 200 && a.took > 10*time.Second, "an answer that is not streamed may be silent for 10 s: %d after %s", a.code, a.took.Round(time.Second))
	w.streams(caller)

	// The routers' refusals, and the server's own words.
	w.routers(func(r *router) {
		r.refusal = refuse(typev3.StatusCode_TooManyRequests, "inference error: ResourceExhausted")
	})
	a = w.send(call{path: chatPath, token: caller, headers: map[string]string{"tenir-class": "batch"}})
	refused("batch work is refused", a, 429, "model_full", "no room for this request")
	check(a.header.Get("retry-after") == "30", "and it says when to come back: %q", a.header.Get("retry-after"))
	w.routers(func(r *router) {
		r.refusal = refuse(typev3.StatusCode_InternalServerError, "no pods available in datastore")
	})
	refused("the router knows no pod", w.send(chat), 503, "no_pod_ready")
	w.routers(func(r *router) { r.refusal = refuse(typev3.StatusCode_BadRequest, "the body is not JSON") })
	refused("the router cannot read the request", w.send(chat), 400, "request_refused", "the body is not JSON")
	w.routers(func(r *router) { r.refusal = nil })
	a = w.send(call{path: chatPath, token: caller, headers: map[string]string{"x-test-pod": "fail"}})
	check(a.code == 500 && a.body == "the server's own words", "an error of the model's server passes as it is: %d %s", a.code, a.body)

	w.routerDies(chat)
	w.routerFreezes(chat)
	w.routerStops(chat)
	w.renewed(e, chat)
	w.reload(e, f, caller)
}

func (w *world) versionOf(a answer) *version {
	for _, v := range w.versions {
		if v.id == a.reached.Version {
			return v
		}
	}
	return nil
}

func (w *world) routers(change func(*router)) {
	for _, v := range w.versions {
		v.router.set(change)
	}
}

// counter is one of the routes' counts of finished requests.
func (w *world) counter(route string) int {
	_, body := w.status("/metrics")
	total := 0
	for _, line := range strings.Split(body, "\n") {
		if strings.HasPrefix(line, "envoy_vhost_route_upstream_rq_completed") && strings.Contains(line, `"`+route+`"`) ||
			strings.HasPrefix(line, "envoy_vhost_route_upstream_rq_completed") && strings.Contains(line, "="+strconv.Quote(route)) {
			fields := strings.Fields(line)
			n, _ := strconv.Atoi(fields[len(fields)-1])
			total += n
		}
	}
	return total
}

func (w *world) noPods(e *envoy, f *files) {
	chat := call{path: chatPath, token: w.pod("support-apps", "assistant")}
	if w.native == "" {
		w.name(w.versions[2])
	} else {
		empty, err := w.files()
		if err != nil {
			check(false, "the files: %v", err)
			return
		}
		empty.each("/pods", func(cluster object) { local(cluster, []any{}) })
		empty.remark("no-pods")
		if err := e.placeRoutes(empty); err != nil {
			check(false, "the files: %v", err)
		}
	}
	var a answer
	took, gone := eventually(15*time.Second, func() bool {
		a = w.send(chat)
		return a.code != http.StatusOK
	})
	check(gone, "with no ready pod, no request is answered after %s", took.Round(100*time.Millisecond))
	refused("no pod is ready", a, 503, "no_pod_ready")
	if w.native == "" {
		w.name(w.versions...)
	} else {
		_ = e.placeRoutes(f)
	}
	took, back := eventually(15*time.Second, func() bool { return w.send(chat).code == http.StatusOK })
	check(back, "with pods again, one answers after %s", took.Round(100*time.Millisecond))
}

func (w *world) streams(caller string) {
	open := func(how string) (*http.Response, error) {
		req, err := http.NewRequest(http.MethodPost, "https://"+doorHost+chatPath, strings.NewReader(`{"stream":true}`))
		if err != nil {
			return nil, err
		}
		req.Header.Set("authorization", "Bearer "+caller)
		req.Header.Set("x-test-pod", how)
		return w.client.Do(req)
	}
	res, err := open("stream:12")
	if err != nil {
		check(false, "a streamed answer: %v", err)
		return
	}
	began, first := time.Now(), time.Duration(0)
	var text []byte
	buffer := make([]byte, 4096)
	for {
		n, rerr := res.Body.Read(buffer)
		if n > 0 && first == 0 {
			first = time.Since(began)
		}
		text = append(text, buffer[:n]...)
		if rerr != nil {
			err = rerr
			break
		}
	}
	res.Body.Close()
	check(errors.Is(err, io.EOF) && bytes.Count(text, []byte("data: ")) == 12 && first < time.Second && time.Since(began) > 10*time.Second,
		"an answer that streams for %s arrives whole, its first event after %s", time.Since(began).Round(time.Second), first.Round(time.Millisecond))

	res, err = open("break")
	if err != nil {
		check(false, "an answer that breaks: %v", err)
		return
	}
	text, err = io.ReadAll(res.Body)
	res.Body.Close()
	check(res.StatusCode == 200 && err != nil && !errors.Is(err, io.EOF) && !bytes.Contains(text, []byte(`"error"`)),
		"a streamed answer that breaks is cut, and nothing is written into it: %d, %v, %q", res.StatusCode, err, text)
}

func (w *world) routerDies(chat call) {
	routers := w.versions[:2]
	for _, v := range routers {
		v.router.questions.die()
		v.router.health.die()
	}
	// The request that finds out cannot go on: its prompt is on its way to
	// the router already. Each version has a router of its own, and the door
	// finds out about each apart.
	first := tally(w.many(60, chat), byPod)
	check(first["503"] <= len(routers)*atOnce, "as its router dies, only requests of that moment are told to come again: %v", first)
	answers := w.many(200, chat)
	pods := tally(answers, byPod)
	slowest := time.Duration(0)
	for _, a := range answers {
		slowest = max(slowest, a.took)
	}
	check(pods["503"] == 0 && len(pods) == 4 && slowest < 4*time.Second,
		"with its router dead, any ready pod of a version answers: %v, the slowest after %s", pods, slowest.Round(time.Millisecond))
	for _, v := range routers {
		if err := errors.Join(v.router.questions.back(), v.router.health.back()); err != nil {
			check(false, "a router comes back: %v", err)
		}
	}
	w.askedAgain("a router that comes back", chat)
}

func (w *world) askedAgain(what string, chat call) {
	took, asked := eventually(20*time.Second, func() bool {
		pods := tally(w.many(20, chat), byPod)
		return pods[w.versions[0].id+"/pod-0"]+pods[w.versions[1].id+"/pod-0"] == 20
	})
	check(asked, "%s is asked again after %s", what, took.Round(100*time.Millisecond))
}

func (w *world) routerFreezes(chat call) {
	w.freeze(true)
	// The door notices by the health check, at most two seconds later.
	time.Sleep(2500 * time.Millisecond)
	slowest := time.Duration(0)
	answers := w.many(200, chat)
	for _, a := range answers {
		slowest = max(slowest, a.took)
	}
	pods := tally(answers, byPod)
	check(pods["503"] == 0 && len(pods) == 4 && slowest < 4*time.Second, "with its router frozen, any ready pod of a version answers: %v, the slowest after %s", pods, slowest.Round(time.Millisecond))
	w.freeze(false)
	w.askedAgain("a router that thaws", chat)
}

// A router that begins to stop says so on its health's port, and goes on
// answering questions with a refusal.
func (w *world) routerStops(chat call) {
	w.stopRouters(true)
	time.Sleep(2500 * time.Millisecond)
	before := w.versions[0].router.count() + w.versions[1].router.count()
	pods := tally(w.many(200, chat), byPod)
	asked := w.versions[0].router.count() + w.versions[1].router.count() - before
	check(asked == 0 && len(pods) == 4, "a router that says it stops is asked nothing: %d questions, %v", asked, pods)
	w.stopRouters(false)
	w.askedAgain("a router that serves again", chat)
}

func (w *world) stopRouters(on bool) {
	w.routers(func(r *router) {
		r.stopping = on
		r.refusal = nil
		if on {
			r.refusal = refuse(typev3.StatusCode_ServiceUnavailable, "shutting down")
		}
	})
}

// renewed puts another certificate in the place of the door's, as the kubelet
// does once cert-manager renewed it.
func (w *world) renewed(e *envoy, chat call) {
	first := w.send(chat).serial
	if err := place(filepath.Join(e.dir, "run/door/serving"), 2, map[string][]byte{"tls.crt": w.pki.renewedCert, "tls.key": w.pki.renewedKey}); err != nil {
		check(false, "the renewed certificate: %v", err)
		return
	}
	var a answer
	took, shown := eventually(10*time.Second, func() bool {
		w.client.CloseIdleConnections()
		a = w.send(chat)
		return a.code == 200 && a.serial != first
	})
	check(shown, "a renewed certificate is shown to new connections, with no restart, after %s: %d", took.Round(100*time.Millisecond), a.code)
}

// reload moves every request to the newer version while requests are sent.
func (w *world) reload(e *envoy, f *files, caller string) {
	next, err := w.files()
	if err != nil {
		check(false, "the files: %v", err)
		return
	}
	next.eachRoute(func(action object) {
		clusters := at(action, "weighted_clusters", "clusters").([]any)
		if len(clusters) == 2 {
			action["weighted_clusters"].(object)["clusters"] = clusters[1:]
		}
	})
	next.remark(strings.Repeat("0", len(f.version)))
	chat := call{path: chatPath, token: caller}
	stop, done := make(chan struct{}), make(chan map[string]int)
	go func() {
		found := map[string]int{}
		for {
			select {
			case <-stop:
				done <- found
				return
			default:
				found[strconv.Itoa(w.send(chat).code)]++
			}
		}
	}()
	time.Sleep(500 * time.Millisecond)
	if err := e.placeRoutes(next); err != nil {
		check(false, "the new files: %v", err)
	}
	took, held := eventually(10*time.Second, func() bool {
		code, _ := w.status("/routes/" + next.version)
		_, body := w.status("/loaded")
		return code == 200 && strings.Contains(body, `cds.version_text: "`+next.version+`"`)
	})
	check(held, "new routes and clusters are held %s after they are written", took.Round(10*time.Millisecond))
	code, _ := w.status("/routes/" + f.version)
	check(code == 404, "and the ones before are not (%d)", code)
	split := tally(w.many(100, chat), byVersion)
	check(split[w.versions[1].id] == 100, "every request goes to the one version left: %v", split)
	close(stop)
	during := <-done
	check(len(during) == 1 && during["200"] > 0, "no request failed meanwhile: %v", during)
	select {
	case <-e.done:
		check(false, "Envoy ended")
	default:
		check(true, "Envoy did not restart")
	}

	// A clusters file that Envoy refuses in part.
	bad, err := w.files()
	if err != nil {
		check(false, "the files: %v", err)
		return
	}
	bad.each("5e4673b0/pods", func(cluster object) { cluster["connect_timeout"] = "-1s" })
	bad.remark(strings.Repeat("1", len(f.version)))
	if err := e.placeRoutes(bad); err != nil {
		check(false, "the bad files: %v", err)
	}
	time.Sleep(2 * time.Second)
	_, body := w.status("/loaded")
	check(!strings.Contains(body, bad.version), "a clusters file that Envoy refuses in part does not count as loaded: %s", strings.TrimSpace(body))
	check(w.send(chat).code == 200, "and requests are answered as before")
}

// logs reads what Envoy wrote in the whole run.
func (w *world) logs(e *envoy) {
	text := e.log.String() + e.requests.String()
	for _, canary := range []string{promptCanary, answerCanary, classCanary, queryCanary} {
		check(!strings.Contains(text, canary), "no log line holds %s", canary)
	}
	lines, held := 0, true
	var one string
	for _, line := range strings.Split(e.requests.String(), "\n") {
		if !strings.HasPrefix(line, "{") {
			continue
		}
		lines++
		var entry map[string]any
		if err := json.Unmarshal([]byte(line), &entry); err != nil || entry["path"] != nil {
			held = false
		}
		if entry["code"] == float64(200) && entry["class"] == "named" && one == "" {
			one = line
		}
	}
	check(lines > 0 && held && strings.Contains(one, "system:serviceaccount:support-apps:assistant") && strings.Contains(one, "support/support-assistant") && strings.Contains(one, "-chat"),
		"each request has a line that says which model answered whom: %d lines, such as %s", lines, one)
}

// ping sets how often a router's connection is pinged.
func ping(interval string) func(object) {
	return func(cluster object) {
		at(cluster, "typed_extension_protocol_options", "envoy.extensions.upstreams.http.v3.HttpProtocolOptions", "explicit_http_config",
			"http2_protocol_options", "connection_keepalive").(object)["interval"] = interval
	}
}

// frozenWhileAsked sends one request that waits at its router when every
// router freezes, and says how it ended.
func (w *world) frozenWhileAsked(c call, within time.Duration) answer {
	w.routers(func(r *router) { r.hold = 2 * time.Second })
	c.within = within
	waiting := make(chan answer)
	go func() { waiting <- w.send(c) }()
	time.Sleep(time.Second)
	w.freeze(true)
	a := <-waiting
	w.routers(func(r *router) { r.hold = 0 })
	w.freeze(false)
	return a
}

func (w *world) freeze(on bool) {
	for _, v := range w.versions {
		v.router.questions.freeze(on)
		v.router.health.freeze(on)
	}
}

type variant struct {
	name   string
	change func(*files)
	before func()
	holds  func(name string)
}

// The files with one thing changed, and what then happens.
func (w *world) variants() []variant {
	caller := w.pod("support-apps", "assistant")
	chat := call{path: chatPath, token: caller, headers: map[string]string{"tenir-class": "chat"}}
	older, newer := w.versions[0], w.versions[1]
	settle := func() {
		eventually(5*time.Second, func() bool {
			before := older.router.count() + newer.router.count()
			w.send(chat)
			return older.router.count()+newer.router.count() > before
		})
	}
	onRouters := func(change func(object)) func(*files) {
		return func(f *files) { f.each("/router", change) }
	}
	variants := []variant{
		{
			name:   "without making the question for a request alone",
			change: func(f *files) { f.asker()["typed_config"] = f.question() },
			holds: func(name string) {
				settle()
				for _, one := range []struct {
					what string
					call call
					code int
					kind string
				}{
					{"an account that the model does not name", call{path: chatPath, token: w.pod("elsewhere", "batch-job")}, 403, "caller_not_allowed"},
					{"no token", call{path: chatPath}, 401, "invalid_token"},
					{"an upgrade to another protocol", call{path: chatPath, token: caller, headers: map[string]string{"connection": "upgrade", "upgrade": "websocket"}}, 403, "request_refused"},
				} {
					before := w.streamsToRouters()
					refused(name+", "+one.what+" is refused all the same", w.send(one.call), one.code, one.kind)
					opened := w.streamsToRouters() - before
					check(opened == 1, "%s, and a router hears of %s: %d streams", name, one.what, opened)
				}
			},
		},
		{
			name:   "without the metadata the router may send",
			change: func(f *files) { remove(f.question(), "metadata_options") },
			holds: func(name string) {
				settle()
				pods := tally(w.many(200, chat), byPod)
				check(len(pods) == 4, "%s, its choice is dropped: %v", name, pods)
			},
		},
		{
			name:   "without the fallback when the router does not answer",
			change: func(f *files) { remove(f.question(), "failure_mode_allow") },
			holds: func(name string) {
				settle()
				for _, v := range []*version{older, newer} {
					v.router.questions.die()
					v.router.health.die()
				}
				time.Sleep(2500 * time.Millisecond)
				refused(name+", a dead router takes its version with it", w.send(chat), 503, "no_pod_ready")
				for _, v := range []*version{older, newer} {
					_ = errors.Join(v.router.questions.back(), v.router.health.back())
				}
			},
		},
		{
			name:   "without the list of what the router is shown",
			change: func(f *files) { remove(f.question(), "forward_rules") },
			holds: func(name string) {
				settle()
				c := chat
				c.headers = map[string]string{"tenir-class": "chat", "prefer": "if-available"}
				v := w.versionOf(w.send(c))
				check(v != nil && v.router.last().headers["prefer"] == "if-available", "%s, a caller's own header reaches it", name)
			},
		},
		{
			name:   "without keeping a long prompt",
			change: func(f *files) { remove(f.routes, "resources", 0, "virtual_hosts", 0, "request_body_buffer_limit") },
			holds: func(name string) {
				settle()
				older.pods[0].stop()
				newer.pods[0].stop()
				time.Sleep(500 * time.Millisecond)
				c := chat
				c.client, c.long = w.client2, longPrompt
				// The refused connection sometimes comes back before more of
				// the prompt arrived than is kept without the limit. That
				// request has a second try, so one alone proves nothing.
				answers := tally(w.many(40, c), byPod)
				check(answers["503"] > 0, "%s, one can have no second try: %v", name, answers)
				_ = errors.Join(older.pods[0].start(), newer.pods[0].start())
			},
		},
		{
			name:   "without keeping the route",
			change: func(f *files) { remove(f.question(), "route_cache_action") },
			holds: func(name string) {
				settle()
				w.routers(func(r *router) { r.reclass = "another" })
				w.send(chat)
				moved := w.counter("support/support-assistant/unknown")
				check(moved == 1, "%s, what a router changes in a request changes its route: %d", name, moved)
				w.routers(func(r *router) { r.reclass = "" })
			},
		},
		{
			name:   "without another try",
			change: func(f *files) { f.eachRoute(func(action object) { remove(action, "retry_policy") }) },
			holds: func(name string) {
				settle()
				older.pods[0].stop()
				newer.pods[0].stop()
				refused(name+", a chosen pod that takes no connection fails the request", w.send(chat), 503, "no_pod_ready")
				_ = errors.Join(older.pods[0].start(), newer.pods[0].start())
			},
		},
		{
			name:   "without taking a router out at its first refused connection",
			change: onRouters(func(cluster object) { remove(cluster, "outlier_detection") }),
			holds: func(name string) {
				settle()
				for _, v := range []*version{older, newer} {
					v.router.questions.die()
					v.router.health.die()
				}
				first := tally(w.many(60, chat), byPod)
				check(first["503"] > 2*atOnce, "%s, more requests fail until its health does: %v", name, first)
				for _, v := range []*version{older, newer} {
					_ = errors.Join(v.router.questions.back(), v.router.health.back())
				}
			},
		},
		{
			name: "without the health of the router on its own port",
			change: onRouters(func(cluster object) {
				remove(cluster, "health_checks")
			}),
			holds: func(name string) {
				settle()
				w.stopRouters(true)
				time.Sleep(2500 * time.Millisecond)
				refused(name+", one that stops is still asked", w.send(chat), 503, "no_pod_ready")
				w.stopRouters(false)
			},
		},
		{
			name: "without the panic threshold at zero",
			change: onRouters(func(cluster object) {
				remove(cluster, "common_lb_config")
			}),
			holds: func(name string) {
				settle()
				w.stopRouters(true)
				time.Sleep(2500 * time.Millisecond)
				refused(name+", an unhealthy router is still asked", w.send(chat), 503, "no_pod_ready")
				w.stopRouters(false)
			},
		},
		{
			name: "without the ping",
			change: onRouters(func(cluster object) {
				options := at(cluster, "typed_extension_protocol_options", "envoy.extensions.upstreams.http.v3.HttpProtocolOptions", "explicit_http_config", "http2_protocol_options")
				remove(options, "connection_keepalive")
			}),
			holds: func(name string) {
				settle()
				a := w.frozenWhileAsked(chat, 12*time.Second)
				check(errors.Is(a.err, context.DeadlineExceeded), "%s, a request that waits at a router as it freezes hangs: %v after %s", name, a.err, a.took.Round(time.Second))
			},
		},
		{
			name:   "with a ping of the router each second",
			change: onRouters(ping("1s")),
			holds: func(name string) {
				settle()
				a := w.send(call{path: chatPath, token: caller, headers: map[string]string{"x-test-pod": "silent"}})
				check(a.code == 503 && a.took < 8*time.Second, "%s, the router closes the connection and a silent answer with it: %d after %s", name, a.code, a.took.Round(100*time.Millisecond))
			},
		},
		{
			// The door's own interval is minutes long. Three seconds show
			// what the ping does, before the router minds.
			name:   "with a ping of the router every three seconds",
			change: onRouters(ping("3s")),
			holds: func(name string) {
				settle()
				a := w.frozenWhileAsked(chat, 12*time.Second)
				refused(name+", a request that waits at one as it freezes is told to come again", a, 503, "no_pod_ready")
				check(a.took < 9*time.Second, "and hears it after %s", a.took.Round(100*time.Millisecond))
			},
		},
		{
			name: "with an answer that stays silent for longer than the door waits",
			change: func(f *files) {
				f.manager()["stream_idle_timeout"] = "2s"
				f.eachRoute(func(action object) { action["idle_timeout"] = "2s" })
			},
			holds: func(name string) {
				settle()
				a := w.send(call{path: chatPath, token: caller, headers: map[string]string{"x-test-pod": "silent"}})
				refused(name, a, 504, "no_answer_in_time", "Nothing came")
			},
		},
		{
			name:   "with no keys to check a token by",
			change: func(*files) {},
			before: func() { _ = w.keys.Close() },
			holds: func(name string) {
				w.atTheDoor(name, chat, 503, "tokens_not_checked", "cannot check tokens")
				code, _ := w.status("/keys/pod")
				check(code != 200, "%s, the status listener says so (%d)", name, code)
			},
		},
	}
	if w.native != "" {
		return variants
	}
	// Outside a container the files say nothing of its memory. The keys are
	// gone after the last of the others, so this comes before it.
	last := len(variants) - 1
	return slices.Insert(variants, last, variant{
		name: "with a door that is short of memory",
		change: func(f *files) {
			for _, action := range at(f.bootstrap, "overload_manager", "actions").([]any) {
				if action.(object)["name"] == "envoy.overload_actions.stop_accepting_requests" {
					at(action, "triggers", 0, "threshold").(object)["value"] = 0.0
				}
			}
		},
		holds: func(name string) {
			eventually(5*time.Second, func() bool { return w.send(chat).code == http.StatusServiceUnavailable })
			w.atTheDoor(name, chat, 503, "door_overloaded", "short of memory")
		},
	})
}
