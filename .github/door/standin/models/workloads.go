// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"crypto/tls"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"path/filepath"
	"regexp"
	"strings"
	"time"
)

const (
	idpAddress    = "127.0.3.1"
	idpNativePort = 29443
	// What a token for the agents' door is made for.
	agentsAudience = "https://agents.tenir-door.svc"

	runID   = "20261120t070003-7f3a"
	session = "4be1a3c5d7e90f1a2b3c"
	// What the egress rule asks a token to live, in Tenir's render.
	tokenLives = 15 * time.Minute
)

// workload is a run's or a session's token, as Agent Substrate signs it.
func (w *world) workload(actor string) string {
	return signed(w.idpKey, idpIssuer, "actor/"+actor, audience, tokenLives)
}

// serveIdp stands in for Agent Substrate's issuer, with a certificate of the
// authority that the door trusts for it.
func (w *world) serveIdp() error {
	at := idpAddress + ":443"
	if w.native != "" {
		at = fmt.Sprintf("127.0.0.1:%d", idpNativePort)
	}
	listen, err := tls.Listen("tcp", at, &tls.Config{Certificates: []tls.Certificate{w.pki.idp}, MinVersion: tls.VersionTLS12})
	if err != nil {
		return err
	}
	set := keySet(w.idpKey)
	mux := http.NewServeMux()
	mux.HandleFunc("/openid/v1/jwks", func(out http.ResponseWriter, _ *http.Request) { _, _ = out.Write(set) })
	w.idp = &http.Server{Handler: mux, ReadHeaderTimeout: 5 * time.Second}
	go func(server *http.Server, listen net.Listener) { _ = server.Serve(listen) }(w.idp, listen)
	return nil
}

// calledByWorkloads runs the door of a platform where a task names a model.
func (w *world) calledByWorkloads(root string, matches *regexp.Regexp) error {
	door, err := readSnapshot(filepath.Join(root, "crates/tenir-packs/tests/snapshots/models__the_door_that_a_task_calls.snap"))
	if err != nil {
		return err
	}
	w.door = door
	// The cases before these end with nobody serving the API server's keys.
	_ = w.keys.Close()
	if err := w.serveKeys(); err != nil {
		return err
	}
	for _, run := range []struct {
		name  string
		idp   bool
		cases func(*envoy)
	}{
		{"called by tasks and agents", true, w.workloadsCall},
		{"called by tasks and agents without their issuer", false, w.withoutTheIssuer},
	} {
		if !matches.MatchString(run.name) {
			continue
		}
		if run.idp {
			if err := w.serveIdp(); err != nil {
				return err
			}
		}
		f, err := w.files()
		if err != nil {
			return err
		}
		e, err := w.start(strings.ReplaceAll(run.name, " ", "-"), f)
		if err != nil {
			return err
		}
		run.cases(e)
		e.stop()
		if run.idp {
			_ = w.idp.Close()
		}
	}
	return nil
}

func (w *world) workloadsCall(e *envoy) {
	chat := map[string]string{"tenir-class": "chat"}
	run := w.workload("growth/triage--" + runID)
	pod := w.pod("support-apps", "assistant")
	// The egress gateway calls the second name.
	from := func(token, path string) call {
		return call{host: workloadsHost, client: w.gateway, path: path, token: token, headers: chat}
	}
	_, up := eventually(10*time.Second, func() bool { return w.send(from(run, chatPath)).code == http.StatusOK })
	check(up, "a run of growth/triage, which the model lists, is answered at the second name")

	// Which certificate each name has.
	first := w.send(call{path: chatPath, token: pod, headers: chat})
	second := w.send(from(run, chatPath))
	check(first.code == 200 && second.code == 200 && first.serial != second.serial, "each name has its own certificate: %s and %s (%v, %v)", first.serial, second.serial, first.err, second.err)
	a := w.send(call{client: w.gateway, path: chatPath, token: pod})
	check(a.err != nil, "the first name still shows the certificate that pods trust, and not the one that has its name too: %v", a.err)

	// Who passes.
	for _, actor := range []string{"growth/triage--s1f2e3d-" + runID, "growth/triage--" + session, "growth/triage--p" + session} {
		a = w.send(from(w.workload(actor), chatPath))
		check(a.code == 200, "%s passes: %d", actor, a.code)
	}
	a = w.send(from(run, chatPath))
	reached := ""
	for name := range a.reached.Headers {
		if strings.HasPrefix(name, "tenir-door-") || name == "authorization" {
			reached += " " + name
		}
	}
	check(a.code == 200 && a.reached.Path == "/v1/chat/completions" && reached == "", "its call reaches a pod as any other's, without its token or its name:%s", reached)
	list := from(run, assistant+"/v1/models")
	list.method = http.MethodGet
	a = w.send(list)
	check(a.code == 200, "and it may read the list of models: %d", a.code)
	named := w.counter("support/support-assistant/named")
	w.send(from(run, chatPath))
	check(w.counter("support/support-assistant/named") == named+1, "its calls are counted with those of pods")

	// Two versions answer the model's callers, and a run's calls go to both.
	answered := map[string]int{}
	for range 100 {
		if v := w.versionOf(w.send(from(run, chatPath))); v != nil {
			answered[v.id]++
		}
	}
	older, newer := answered[w.versions[0].id], answered[w.versions[1].id]
	check(older > 0 && newer > older && older+newer == 100, "a run's calls are split between two versions as those of pods are, 20 to 80: %d to %d", older, newer)

	// Tokens. One of each issuer is for its own callers alone.
	subject := "actor/growth/triage--" + runID
	for what, token := range map[string]string{
		"a run's token for the agents' door":                   signed(w.idpKey, idpIssuer, subject, agentsAudience, tokenLives),
		"a token of a run that ended":                          signed(w.idpKey, idpIssuer, subject, audience, -5*time.Minute),
		"a run's token that somebody else signed":              signed(w.stranger, idpIssuer, subject, audience, tokenLives),
		"a run's token that the API server's key signed":       signed(w.key, idpIssuer, subject, audience, tokenLives),
		"a pod's token that Agent Substrate's key signed":      signed(w.idpKey, issuer, "system:serviceaccount:support-apps:assistant", audience, tokenLives),
		"a run's token that lives longer than Tenir asks for":  signed(w.idpKey, idpIssuer, subject, audience, 2*time.Hour),
		"what the caller wrote where the gateway put no token": "anything",
	} {
		w.atTheDoor(what, from(token, chatPath), 401, "invalid_token", audience, "https://"+workloadsHost)
	}
	w.atTheDoor("a run without a token", from("", chatPath), 401, "invalid_token")

	// Callers.
	for what, one := range map[string][2]string{
		"a run of a task the model does not list":       {"growth/other--" + runID, "growth/other"},
		"a task of the same name in another team":       {"support/triage--" + runID, "support/triage"},
		"a task whose name begins the same":             {"growth/triage--x--" + runID, "growth/triage--x"},
		"a run of a trial":                              {"tenir-trial/triage--t214-" + runID, "actor/tenir-trial/triage--t214-" + runID},
		"a trial's run in the atespace of the team":     {"growth/triage--t214-" + runID, "actor/growth/triage--t214-" + runID},
		"an actor whose name Tenir did not make":        {"growth/triage--mine", "actor/growth/triage--mine"},
		"a session of an agent the model does not list": {"growth/notes--" + session, "growth/notes"},
	} {
		w.atTheDoor(what, from(w.workload(one[0]), chatPath), 403, "caller_not_allowed", "sees you as "+one[1]+", which", "Ask the team support", "<team>/<name> for a task or an agent")
	}
	w.atTheDoor("a pod's name in a run's token", from(signed(w.idpKey, idpIssuer, "system:serviceaccount:support-apps:assistant", audience, tokenLives), chatPath), 403, "caller_not_allowed")
	w.atTheDoor("a run's name in a pod's token", from(w.token(w.key, subject, audience, tokenLives), chatPath), 403, "caller_not_allowed")
	forged := from(w.pod("elsewhere", "batch-job"), chatPath)
	forged.headers = map[string]string{"tenir-class": "chat", "tenir-door-workload": subject}
	w.atTheDoor("a pod that says it is a run", forged, 403, "caller_not_allowed", "system:serviceaccount:elsewhere:batch-job")
	nightly := w.workload("growth/nightly--" + runID)
	for _, path := range []string{chatPath, assistant + "/v1/embeddings"} {
		w.atTheDoor("a task that the model dropped, "+path, from(nightly, path), 403, "caller_not_allowed", "growth/nightly", "Ask the team support to add you")
	}
	w.atTheDoor("a run on a proof's path", from(run, "/support/triage@"+w.versions[2].id+"/v1/chat/completions"), 403, "caller_not_allowed", "growth/triage")

	// Models that are not there.
	w.atTheDoor("a model nobody knows, for a run", from(run, "/support/nothing/v1/chat/completions"), 404, "model_not_found", "https://"+workloadsHost+"/<team>/<model>/v1", "https://"+doorHost+"/<team>/<model>/v1")
	w.atTheDoor("a model that was retired, for a run", from(w.workload("support/triage--"+runID), "/support/drafts/v1/chat/completions"), 404, "model_retired", "support/drafts was retired on 2026-12-20")

	// A pod at the second name, and a run at the first.
	a = w.send(from(pod, chatPath))
	check(a.code == 200, "a pod that the model lists passes at the second name too: %d", a.code)
	other := w.pod("elsewhere", "batch-job")
	w.atTheDoor("one that it does not list is refused there", from(other, chatPath), 403, "caller_not_allowed", "system:serviceaccount:elsewhere:batch-job")
	there, here := w.send(from(other, chatPath)), w.send(call{path: chatPath, token: other, headers: chat})
	check(there.code == here.code && there.body == here.body && here.body != "", "in the words of the first name: %s", strings.TrimSpace(there.body))
	a = w.send(call{path: chatPath, token: run, headers: chat})
	check(a.code == 200, "a run is the same caller at the first name: %d", a.code)

	// What the log says of it.
	of := func() (line string) {
		for _, text := range strings.Split(e.requests.String(), "\n") {
			var entry map[string]any
			if json.Unmarshal([]byte(text), &entry) == nil && entry["workload"] == "growth/triage" && entry["actor"] == subject && entry["caller"] == nil && entry["code"] == float64(200) {
				return text
			}
		}
		return ""
	}
	_, logged := eventually(15*time.Second, func() bool { return of() != "" })
	check(logged, "the log says which task called, and by which run: %s", of())
	check(!strings.Contains(e.requests.String(), promptCanary), "and nothing of what it asked")
}

// withoutTheIssuer has the door read no key of Agent Substrate.
func (w *world) withoutTheIssuer(*envoy) {
	pod := call{path: chatPath, token: w.pod("support-apps", "assistant")}
	_, up := eventually(10*time.Second, func() bool { return w.send(pod).code == http.StatusOK })
	check(up, "without Agent Substrate's issuer, the door comes up and pods are answered")
	run := call{host: workloadsHost, client: w.gateway, path: chatPath, token: w.workload("growth/triage--" + runID)}
	w.atTheDoor("a run is told to come again", run, 503, "tokens_not_checked", "Send the request again")
}
