// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// Stand-ins for what the door talks to, for CI's job `door` alone: a team's
// session driver, Agent Substrate's router, Agent Substrate's issuer of
// actor tokens, and the API server's two URLs that the key relay fetches.
// None of them is Tenir's or Agent Substrate's code; each does
// just enough for the job to see what the door sends and what it lets
// through.
//
//	standin driver --listen 127.0.0.3:9001 --team growth --cert … --key … --ca … --out <dir> \
//	  --health-service <name> [--health-file <file>]
//	standin router --listen 127.0.0.4:443 --cert … --key … --ca … --out <dir>
//	standin issuer --listen 127.0.0.5:443 --cert … --key … --jwks <file>
//	standin apiserver --listen 127.0.0.6:443 --cert … --key … --jwks <file> --discovery <file> --out <dir>
//
// The driver serves Envoy's external authorisation and its access log
// service on one port, over TLS, and asks for the door's client
// certificate, as a driver does. It learns which agent and
// which route from the check's context extension `route`, which the door's
// route sets, and answers each check as the request's header
// `x-test-answer` tells it:
//
//	own              OK, ate-target-actor: <route's team>/<agent>--s1
//	other            OK, ate-target-actor: <the other team>/<agent>--s1
//	prefix           OK, ate-target-actor: <route's team>x/<agent>--s1
//	two              OK, two ate-target-actor values of the route's team,
//	                 the second appended
//	empty            OK, ate-target-actor: <route's team>/
//	upper            OK, ate-target-actor: <route's team>/<Agent>--s1
//	space            OK, ate-target-actor: <route's team>/<agent>--s1 and a
//	                 trailing space
//	slash            OK, ate-target-actor: <route's team>/<agent>/x--s1
//	dot              OK, ate-target-actor: <route's team>/<agent>.x--s1
//	none             OK, and no header
//	extra:<name>     OK with own's header, and <name>: forged
//	remove:<name>    OK with own's header, and <name> removed
//	respond:<name>   OK with own's header, and the response header
//	                 <name>: forged-by-the-driver, with the marker
//	                 x-test-cookie-sent-by-driver: respond beside it
//	deny             denied, 403
//	redirect         denied, 307, with location: https://elsewhere.example/from-the-driver
//	later            denied, 503, with retry-after: 2 and a body, as a
//	                 driver's refusal for a passing condition
//	slow:<ms>        own's answer, sent <ms> milliseconds after the check
//	                 came: past the door's deadline, the door answers
//	                 without it
//
// The driver also serves gRPC's health protocol on the same port, as a
// driver does. It answers `grpc.health.v1.Health/Check` for
// the service --health-service, and NOT_FOUND for any other. Its answer is
// SERVING when there is no --health-file, and otherwise what the file holds
// when asked, so that the job can change a replica's answer while it runs:
//
//	SERVING [ms]      SERVING, sent ms milliseconds after it was worked out
//	NOT_SERVING [ms]  NOT_SERVING, the same way; so is anything else
//	SILENT            no answer at all: the check waits until the door
//	                  gives it up, and the replica does not serve
//	LAST ms           SERVING, worked out when asked, and the replica stops
//	                  serving at that moment: it writes `SILENT` to the file
//	                  before it waits ms milliseconds and sends the SERVING
//	                  it worked out, as a driver whose lease ends just after
//	                  it answered, with its answer slow to arrive and none
//	                  after it
//
// It reads the file once for each check, and works out from that one read
// both what it answers and what it records. It writes each health check to
// <out>/health.jsonl: `ms`, when it was asked and worked out its answer;
// `sent`, when it sent it, or when the door gave up a check it did not
// answer; the service asked; the answer, NONE for a check it did not
// answer; `stopped` on the check whose answer was its last SERVING; and
// `given_up` when the door had given the check up before the answer went.
// While its answer is not SERVING it ends every access log stream it holds,
// within a tenth of a second, as a driver that does not lead must.
//
// A request with the header `x-test-set-cookie` has its driver's answer,
// whatever it is, add the response header `set-cookie: from-the-driver=1`
// and the marker `x-test-cookie-sent-by-driver: 1` beside it, and the
// router's answer `set-cookie: from-the-agent=1` and the marker
// `x-test-cookie-sent-by-agent: 1`. The door removes `set-cookie` and not the
// markers, so a marker that reached the caller shows that a cookie was sent
// with it.
//
// A request with the header `x-test-dead-process` gets from the router
// what Agent Substrate's router answers for an actor whose process exited:
// 503, `text/plain`, and Envoy's words for a connection reset before the
// answer's headers, `… reset reason: connection termination`, as seen on a
// real Agent Substrate, with no `x-envoy-upstream-service-time`: the
// router wrote it itself. With the value `agent`, the same answer comes
// from the agent's own process, which the router marks as it marks every
// answer an actor sends: with `x-envoy-upstream-service-time`.
//
// A request with the header `x-test-router-refuses` gets from the router
// its own 503 for a session Agent Substrate reads crashed, in Agent
// Substrate's words, with no `x-envoy-upstream-service-time`: the router
// wrote it. With the value `agent`, the agent's own process sends the same
// answer, which the router marks with that header.
//
// A request with the header `x-test-router-says` gets from the router one
// of its own replies, with no `x-envoy-upstream-service-time`, as Agent
// Substrate's router writes them itself: `resuming`, 503 that the session
// is still resuming; `no-room`, 503 that no worker has room; `failed`, 500
// that the resume failed.
//
// A request with the header `x-test-forge-mark` gets the agent's own answer
// on which the agent sets the door's mark of an agent's own answer,
// `tenir-door-agent: forged`, with the marker `x-test-mark-sent-by-agent`:
// the door drops the agent's, and adds its own on a candidate route alone.
//
// A request with the header `x-test-restored` gets from the router an
// answer on which the agent says `Tenir-Session-Restored:
// 1999-01-01T00:00:00Z` itself, with the marker
// `x-test-restored-sent-by-agent`: the door drops the agent's header, so a
// caller reads the driver's alone.
//
// A request with the header `x-test-redirect` gets from the router the
// answer 302, `location: https://elsewhere.example/from-the-agent`, with its
// echo as the body.
//
// A request with the header `x-test-driver-service-time` has the driver's
// answer, an allow and a refusal alike, add the router's own header
// `x-envoy-upstream-service-time: 3`, with the marker
// `x-test-service-time-sent-by-driver: 1`: a driver that does so causes the
// door's mark of an agent's own answer on a candidate route, since the mark
// is worked out after the driver's headers are on the answer.
//
// A request with the header `x-test-forge-refusal` forges the door's
// refusal for a full budget: with `agent`, the router answers 503 with
// `tenir-door-refusal: team-full`, `retry-after: 1` and the marker
// `x-test-refusal-sent-by-agent: 1`; with `driver`, the driver's answer,
// an allow and a refusal alike, adds `tenir-door-refusal: team-full` and the
// marker `x-test-refusal-sent-by-driver: 1`; with `driver:<value>`, the
// driver's answer adds `tenir-door-refusal: <value>`, another header of the
// door's, `tenir-door-from-the-driver: 1`, and the same marker. The door
// removes the first and not the markers, so a marker that reached the caller
// shows that the header was sent with it. With `x-test-forge-value: <value>`
// on the request, the agent's and the plain driver's forgery set
// `tenir-door-refusal: <value>` instead of `team-full`, and the agent's
// `retry-after: 2`, as the door's own refusal without the driver does.
//
// It writes each check it got to <out>/checks.jsonl, with the request's
// headers, path, context extensions and metadata, and each access log
// entry to <out>/access.jsonl, one JSON object a line. Each line of the three
// files has `ms`, the time it was written in milliseconds since the epoch.
//
// The router echoes, as JSON, the request it got: its method, path and
// headers. It asks for the door's client certificate, and writes each
// request to <out>/router.jsonl. The issuer serves a JWKS at
// /openid/v1/jwks.
//
// The API server serves the files --jwks at /openid/v1/jwks, as
// application/jwk-set+json, and --discovery at
// /.well-known/openid-configuration, as application/json, each read again
// for every request, so that the job can change what it answers; anything
// else is 404. As the real API server does, it answers 406 to a request
// whose Accept admits neither the route's type nor */*. It writes each
// request's method, path, Accept and Authorization to
// <out>/apiserver.jsonl: the job's token for the key relay is a test value.
package main

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	core "github.com/envoyproxy/go-control-plane/envoy/config/core/v3"
	accesslog "github.com/envoyproxy/go-control-plane/envoy/service/accesslog/v3"
	auth "github.com/envoyproxy/go-control-plane/envoy/service/auth/v3"
	typev3 "github.com/envoyproxy/go-control-plane/envoy/type/v3"
	"google.golang.org/genproto/googleapis/rpc/code"
	"google.golang.org/genproto/googleapis/rpc/status"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	healthpb "google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/keepalive"
	grpcstatus "google.golang.org/grpc/status"
	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/types/known/wrapperspb"
)

func main() {
	if len(os.Args) < 2 {
		log.Fatal("usage: standin driver|router|issuer|apiserver|load|streams|hold|conns [flags]")
	}
	mode := os.Args[1]
	if client, ok := clients[mode]; ok {
		client(os.Args[2:])
		return
	}
	flags := flag.NewFlagSet(mode, flag.ExitOnError)
	listen := flags.String("listen", "", "address to listen on")
	cert := flags.String("cert", "", "serving certificate (PEM)")
	key := flags.String("key", "", "serving key (PEM)")
	ca := flags.String("ca", "", "CA that signs the door's client certificate (PEM)")
	team := flags.String("team", "", "the driver's team")
	out := flags.String("out", "", "where to write what came in")
	jwks := flags.String("jwks", "", "the issuer's key set")
	discovery := flags.String("discovery", "", "the API server's discovery document")
	healthService := flags.String("health-service", "", "the service the driver answers in gRPC's health protocol")
	healthFile := flags.String("health-file", "", "the file that holds the driver's health answer")
	if err := flags.Parse(os.Args[2:]); err != nil {
		log.Fatal(err)
	}
	pair, err := tls.LoadX509KeyPair(*cert, *key)
	if err != nil {
		log.Fatal(err)
	}
	config := &tls.Config{Certificates: []tls.Certificate{pair}, MinVersion: tls.VersionTLS12}
	if *ca != "" {
		pem, err := os.ReadFile(*ca)
		if err != nil {
			log.Fatal(err)
		}
		pool := x509.NewCertPool()
		pool.AppendCertsFromPEM(pem)
		config.ClientCAs = pool
		config.ClientAuth = tls.RequireAndVerifyClientCert
	}
	switch mode {
	case "driver":
		driver(*listen, config, *team, *out, *healthService, *healthFile)
	case "router":
		serve(*listen, config, router(*out))
	case "issuer":
		body, err := os.ReadFile(*jwks)
		if err != nil {
			log.Fatal(err)
		}
		mux := http.NewServeMux()
		mux.HandleFunc("/openid/v1/jwks", func(w http.ResponseWriter, _ *http.Request) {
			w.Header().Set("content-type", "application/json")
			_, _ = w.Write(body)
		})
		serve(*listen, config, mux)
	case "apiserver":
		serve(*listen, config, apiserver(*jwks, *discovery, *out))
	default:
		log.Fatalf("no mode %q", mode)
	}
}

func serve(listen string, config *tls.Config, handler http.Handler) {
	server := &http.Server{Addr: listen, Handler: handler, TLSConfig: config}
	log.Printf("serving on %s", listen)
	log.Fatal(server.ListenAndServeTLS("", ""))
}

// lines appends JSON lines to a file, one writer at a time.
type lines struct {
	mu   sync.Mutex
	path string
}

func (l *lines) write(v any) {
	l.mu.Lock()
	defer l.mu.Unlock()
	f, err := os.OpenFile(l.path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
	if err != nil {
		log.Print(err)
		return
	}
	defer f.Close()
	text, _ := json.Marshal(v)
	_, _ = f.Write(append(text, '\n'))
}

// connectionTermination is the body of Envoy's reply for an upstream that
// reset its connection before the answer's headers: what Agent Substrate's
// router answers for an actor whose process exited.
const connectionTermination = "upstream connect error or disconnect/reset before headers. reset reason: connection termination"

func router(out string) http.Handler {
	seen := &lines{path: filepath.Join(out, "router.jsonl")}
	var mu sync.Mutex
	inflight := map[string]int{}
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		headers := map[string][]string{}
		for name, values := range r.Header {
			headers[strings.ToLower(name)] = values
		}
		headers["host"] = []string{r.Host}
		_, _ = io.Copy(io.Discard, r.Body)
		// How many of this team's requests the router holds now, this one
		// among them: the team is the actor's atespace.
		team := strings.SplitN(r.Header.Get("ate-target-actor"), "/", 2)[0]
		mu.Lock()
		inflight[team]++
		now := inflight[team]
		mu.Unlock()
		defer func() {
			mu.Lock()
			inflight[team]--
			mu.Unlock()
		}()
		echo := map[string]any{"method": r.Method, "path": r.URL.RequestURI(), "headers": headers,
			"ms": time.Now().UnixMilli(), "team": team, "inflight": now}
		if r.Header.Get("x-test-set-cookie") != "" {
			w.Header().Set("set-cookie", "from-the-agent=1")
			w.Header().Set("x-test-cookie-sent-by-agent", "1")
			echo["set-cookie"] = "from-the-agent=1"
		}
		seen.write(echo)
		// An agent that answers slowly holds its team's request for this
		// many milliseconds.
		if slow, err := strconv.Atoi(r.Header.Get("x-test-slow")); err == nil {
			time.Sleep(time.Duration(slow) * time.Millisecond)
		}
		// A session whose process is gone: Agent Substrate's router, an
		// Envoy, answers with its own reply for a reset upstream, as the
		// caller read it at the door on a real Agent Substrate, and as a request
		// that a suspend cut reads it.
		if refuses := r.Header.Get("x-test-router-refuses"); refuses != "" {
			if refuses == "agent" {
				w.Header().Set("x-envoy-upstream-service-time", "4")
			}
			w.Header().Set("content-type", "text/plain")
			w.WriteHeader(http.StatusServiceUnavailable)
			_, _ = io.WriteString(w, "actor "+r.Header.Get("ate-target-actor")+" unavailable: AssignWorker prerequisite not met for Actor: "+r.Header.Get("ate-target-actor")+" (got: ACTOR_STATE_CRASHED, want ACTOR_STATE_SUSPENDED)")
			return
		}
		if says := r.Header.Get("x-test-router-says"); says != "" {
			actor := r.Header.Get("ate-target-actor")
			w.Header().Set("content-type", "text/plain")
			switch says {
			case "resuming":
				w.WriteHeader(http.StatusServiceUnavailable)
				_, _ = io.WriteString(w, "actor "+actor+" is still resuming, retry")
			case "no-room":
				w.WriteHeader(http.StatusServiceUnavailable)
				_, _ = io.WriteString(w, "actor "+actor+" unavailable: no worker has room for the actor")
			default:
				w.WriteHeader(http.StatusInternalServerError)
				_, _ = io.WriteString(w, "error resuming actor "+actor)
			}
			return
		}
		if dead := r.Header.Get("x-test-dead-process"); dead != "" {
			if dead == "agent" {
				w.Header().Set("x-envoy-upstream-service-time", "4")
			}
			w.Header().Set("content-type", "text/plain")
			w.WriteHeader(http.StatusServiceUnavailable)
			_, _ = io.WriteString(w, connectionTermination)
			return
		}
		// Agent Substrate's router is an Envoy, and says how long the actor
		// took; the marker beside it, which the door does not remove, shows
		// that this answer was sent with one.
		w.Header().Set("x-envoy-upstream-service-time", "7")
		w.Header().Set("x-test-envoy-sent-by-agent", "1")
		w.Header().Set("content-type", "application/json")
		if r.Header.Get("x-test-forge-mark") != "" {
			w.Header().Set("tenir-door-agent", "forged")
			w.Header().Set("x-test-mark-sent-by-agent", "1")
		}
		if r.Header.Get("x-test-restored") != "" {
			w.Header().Set("tenir-session-restored", "1999-01-01T00:00:00Z")
			w.Header().Set("x-test-restored-sent-by-agent", "1")
		}
		if r.Header.Get("x-test-forge-refusal") == "agent" {
			if value := r.Header.Get("x-test-forge-value"); value != "" {
				w.Header().Set("tenir-door-refusal", value)
				w.Header().Set("retry-after", "2")
			} else {
				w.Header().Set("tenir-door-refusal", "team-full")
				w.Header().Set("retry-after", "1")
			}
			w.Header().Set("x-test-refusal-sent-by-agent", "1")
			w.WriteHeader(http.StatusServiceUnavailable)
		} else if r.Header.Get("x-test-redirect") != "" {
			w.Header().Set("location", "https://elsewhere.example/from-the-agent")
			w.WriteHeader(http.StatusFound)
		}
		_ = json.NewEncoder(w).Encode(echo)
	})
}

func apiserver(jwks, discovery, out string) http.Handler {
	seen := &lines{path: filepath.Join(out, "apiserver.jsonl")}
	files := map[string]string{"/openid/v1/jwks": jwks, "/.well-known/openid-configuration": discovery}
	// What each route produces, as the real API server's routes do: one type
	// each.
	produces := map[string]string{"/openid/v1/jwks": "application/jwk-set+json", "/.well-known/openid-configuration": "application/json"}
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seen.write(map[string]any{"method": r.Method, "path": r.URL.RequestURI(), "authorization": r.Header.Get("authorization"), "accept": r.Header.Get("accept")})
		file, ok := files[r.URL.Path]
		if !ok || r.Method != http.MethodGet {
			http.NotFound(w, r)
			return
		}
		kind := produces[r.URL.Path]
		if !admits(r.Header.Get("accept"), kind) {
			http.Error(w, "406: Not Acceptable", http.StatusNotAcceptable)
			return
		}
		body, err := os.ReadFile(file)
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
		w.Header().Set("content-type", kind)
		_, _ = w.Write(body)
	})
}

// admits is whether a request's Accept takes kind: no Accept, kind itself, or
// */*. The real API server answers 406 to anything else: it refused the key
// relay's request for the key set as application/json (suite run
// 48732380241).
func admits(accept, kind string) bool {
	if strings.TrimSpace(accept) == "" {
		return true
	}
	for _, one := range strings.Split(accept, ",") {
		media := strings.TrimSpace(strings.SplitN(one, ";", 2)[0])
		if strings.EqualFold(media, kind) || media == "*/*" {
			return true
		}
	}
	return false
}

type authServer struct {
	auth.UnimplementedAuthorizationServer
	team   string
	checks *lines
}

func header(name, value string, appendAction core.HeaderValueOption_HeaderAppendAction) *core.HeaderValueOption {
	return &core.HeaderValueOption{
		Header:       &core.HeaderValue{Key: name, Value: value},
		AppendAction: appendAction,
	}
}

func (s *authServer) Check(ctx context.Context, req *auth.CheckRequest) (*auth.CheckResponse, error) {
	response, err := s.answer(ctx, req)
	if err != nil {
		return response, err
	}
	// Every answer, an allow and a refusal alike, sets a header of Envoy's
	// for the caller, with a marker beside it that the door does not remove.
	added := []*core.HeaderValueOption{
		header("x-envoy-from-the-driver", "1", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD),
		header("x-test-envoy-sent-by-driver", "1", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD),
	}
	forge := req.GetAttributes().GetRequest().GetHttp().GetHeaders()["x-test-forge-refusal"]
	if forge == "driver" {
		forged := req.GetAttributes().GetRequest().GetHttp().GetHeaders()["x-test-forge-value"]
		if forged == "" {
			forged = "team-full"
		}
		added = append(added,
			header("tenir-door-refusal", forged, core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD),
			header("x-test-refusal-sent-by-driver", "1", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD))
	} else if value, ok := strings.CutPrefix(forge, "driver:"); ok {
		added = append(added,
			header("tenir-door-refusal", value, core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD),
			header("tenir-door-from-the-driver", "1", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD),
			header("x-test-refusal-sent-by-driver", "1", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD))
	}
	if req.GetAttributes().GetRequest().GetHttp().GetHeaders()["x-test-driver-service-time"] != "" {
		added = append(added,
			header("x-envoy-upstream-service-time", "3", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD),
			header("x-test-service-time-sent-by-driver", "1", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD))
	}
	if req.GetAttributes().GetRequest().GetHttp().GetHeaders()["x-test-set-cookie"] != "" {
		added = append(added,
			header("set-cookie", "from-the-driver=1", core.HeaderValueOption_APPEND_IF_EXISTS_OR_ADD),
			header("x-test-cookie-sent-by-driver", "1", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD))
	}
	if allowed := response.GetOkResponse(); allowed != nil {
		allowed.ResponseHeadersToAdd = append(allowed.ResponseHeadersToAdd, added...)
	} else if denied := response.GetDeniedResponse(); denied != nil {
		denied.Headers = append(denied.Headers, added...)
	}
	return response, nil
}

func (s *authServer) answer(ctx context.Context, req *auth.CheckRequest) (*auth.CheckResponse, error) {
	asked := req.GetAttributes().GetRequest().GetHttp()
	headers := asked.GetHeaders()
	metadata, _ := protojson.Marshal(req.GetAttributes().GetMetadataContext())
	context := req.GetAttributes().GetContextExtensions()
	s.checks.write(map[string]any{
		"ms":       time.Now().UnixMilli(),
		"team":     s.team,
		"path":     asked.GetPath(),
		"query":    asked.GetQuery(),
		"headers":  headers,
		"context":  context,
		"metadata": json.RawMessage(metadata),
	})
	// The route says which agent: <team>/<agent>[/_candidate].
	mark := context["route"]
	agent := "agent"
	if parts := strings.Split(mark, "/"); len(parts) >= 2 {
		agent = parts[1]
	}
	other := "claims"
	if s.team == "claims" {
		other = "growth"
	}
	own := fmt.Sprintf("%s/%s--s1", s.team, agent)
	set := header("ate-target-actor", own, core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD)
	ok := func(headers []*core.HeaderValueOption, remove []string) *auth.CheckResponse {
		return &auth.CheckResponse{
			Status: &status.Status{Code: int32(code.Code_OK)},
			HttpResponse: &auth.CheckResponse_OkResponse{OkResponse: &auth.OkHttpResponse{
				Headers:         headers,
				HeadersToRemove: remove,
			}},
		}
	}
	answer := headers["x-test-answer"]
	if wait, found := strings.CutPrefix(answer, "slow:"); found {
		if ms, err := strconv.Atoi(wait); err == nil {
			select {
			case <-time.After(time.Duration(ms) * time.Millisecond):
			case <-ctx.Done():
				return nil, ctx.Err()
			}
		}
		answer = "own"
	}
	switch {
	case answer == "" || answer == "own":
		return ok([]*core.HeaderValueOption{set}, nil), nil
	case answer == "other":
		return ok([]*core.HeaderValueOption{header("ate-target-actor", fmt.Sprintf("%s/%s--s1", other, agent),
			core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD)}, nil), nil
	case answer == "prefix":
		return ok([]*core.HeaderValueOption{header("ate-target-actor", fmt.Sprintf("%sx/%s--s1", s.team, agent),
			core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD)}, nil), nil
	case answer == "two":
		// Envoy's external authorisation reads the old `append` field, not
		// `append_action`: a second value set with append_action alone
		// replaces the first.
		second := header("ate-target-actor", fmt.Sprintf("%s/%s--s2", s.team, agent), core.HeaderValueOption_APPEND_IF_EXISTS_OR_ADD)
		second.Append = wrapperspb.Bool(true)
		return ok([]*core.HeaderValueOption{set, second}, nil), nil
	case answer == "empty", answer == "upper", answer == "space", answer == "slash", answer == "dot":
		value := map[string]string{
			"empty": s.team + "/",
			"upper": fmt.Sprintf("%s/%s--s1", s.team, strings.ToUpper(agent[:1])+agent[1:]),
			"space": fmt.Sprintf("%s/%s--s1 ", s.team, agent),
			"slash": fmt.Sprintf("%s/%s/x--s1", s.team, agent),
			"dot":   fmt.Sprintf("%s/%s.x--s1", s.team, agent),
		}[answer]
		return ok([]*core.HeaderValueOption{header("ate-target-actor", value,
			core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD)}, nil), nil
	case answer == "none":
		return ok(nil, nil), nil
	case strings.HasPrefix(answer, "respond:"):
		response := ok([]*core.HeaderValueOption{set}, nil)
		response.GetOkResponse().ResponseHeadersToAdd = []*core.HeaderValueOption{
			header(strings.TrimPrefix(answer, "respond:"), "forged-by-the-driver",
				core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD),
			header("x-test-cookie-sent-by-driver", "respond", core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD),
		}
		return response, nil
	case strings.HasPrefix(answer, "extra:"):
		return ok([]*core.HeaderValueOption{set, header(strings.TrimPrefix(answer, "extra:"), "forged",
			core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD)}, nil), nil
	case strings.HasPrefix(answer, "remove:"):
		return ok([]*core.HeaderValueOption{set}, []string{strings.TrimPrefix(answer, "remove:")}), nil
	case answer == "later":
		return &auth.CheckResponse{
			Status: &status.Status{Code: int32(code.Code_PERMISSION_DENIED)},
			HttpResponse: &auth.CheckResponse_DeniedResponse{DeniedResponse: &auth.DeniedHttpResponse{
				Status: &typev3.HttpStatus{Code: typev3.StatusCode_ServiceUnavailable},
				Headers: []*core.HeaderValueOption{header("retry-after", "2",
					core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD)},
				Body: "the driver says try later\n",
			}},
		}, nil
	case answer == "redirect":
		return &auth.CheckResponse{
			Status: &status.Status{Code: int32(code.Code_PERMISSION_DENIED)},
			HttpResponse: &auth.CheckResponse_DeniedResponse{DeniedResponse: &auth.DeniedHttpResponse{
				Status: &typev3.HttpStatus{Code: typev3.StatusCode_TemporaryRedirect},
				Headers: []*core.HeaderValueOption{header("location", "https://elsewhere.example/from-the-driver",
					core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD)},
				Body: "redirected by the driver\n",
			}},
		}, nil
	default:
		return &auth.CheckResponse{
			Status: &status.Status{Code: int32(code.Code_PERMISSION_DENIED)},
			HttpResponse: &auth.CheckResponse_DeniedResponse{DeniedResponse: &auth.DeniedHttpResponse{
				Status: &typev3.HttpStatus{Code: typev3.StatusCode_Forbidden},
				Body:   "denied by the driver\n",
			}},
		}, nil
	}
}

type logServer struct {
	accesslog.UnimplementedAccessLogServiceServer
	team    string
	entries *lines
	health  *healthServer
}

// StreamAccessLogs writes each entry it gets. A replica that does not lead
// ends the stream, as a driver must: Envoy keeps a stream open on the
// replica it began with after that replica's health check fails, and opens
// the next one on a replica that is healthy.
func (s *logServer) StreamAccessLogs(stream accesslog.AccessLogService_StreamAccessLogsServer) error {
	received := make(chan error, 1)
	go func() {
		for {
			message, err := stream.Recv()
			if err != nil {
				received <- err
				return
			}
			for _, entry := range message.GetHttpLogs().GetLogEntry() {
				request := entry.GetRequest()
				s.entries.write(map[string]any{
					"ms":         time.Now().UnixMilli(),
					"team":       s.team,
					"log":        message.GetIdentifier().GetLogName(),
					"path":       request.GetPath(),
					"status":     entry.GetResponse().GetResponseCode().GetValue(),
					"body_bytes": entry.GetResponse().GetResponseBodyBytes(),
					"headers":    request.GetRequestHeaders(),
					"route":      entry.GetCommonProperties().GetRouteName(),
				})
			}
		}
	}()
	tick := time.NewTicker(100 * time.Millisecond)
	defer tick.Stop()
	for {
		select {
		case err := <-received:
			if err == io.EOF {
				return nil
			}
			return err
		case <-tick.C:
			if s.health.answer() != healthpb.HealthCheckResponse_SERVING {
				return grpcstatus.Error(codes.Unavailable, "this replica does not lead")
			}
		}
	}
}

// healthServer answers gRPC's health protocol for one service, as the file
// says when asked.
type healthServer struct {
	healthpb.UnimplementedHealthServer
	service string
	file    string
	seen    *lines
}

// state is what the replica's file says now: its word, and how long its
// answer waits before it is sent.
func (h *healthServer) state() (string, time.Duration) {
	if h.file == "" {
		return "SERVING", 0
	}
	text, err := os.ReadFile(h.file)
	if err != nil {
		return "NOT_SERVING", 0
	}
	fields := strings.Fields(string(text))
	if len(fields) == 0 {
		return "NOT_SERVING", 0
	}
	var delay time.Duration
	if len(fields) > 1 {
		if ms, err := strconv.Atoi(fields[1]); err == nil {
			delay = time.Duration(ms) * time.Millisecond
		}
	}
	return fields[0], delay
}

// serving is the answer a word of the file stands for. A replica told that
// its next SERVING is its last still serves until it works that one out.
func serving(word string) healthpb.HealthCheckResponse_ServingStatus {
	if word == "SERVING" || word == "LAST" {
		return healthpb.HealthCheckResponse_SERVING
	}
	return healthpb.HealthCheckResponse_NOT_SERVING
}

// answer is the replica's health as its file says now.
func (h *healthServer) answer() healthpb.HealthCheckResponse_ServingStatus {
	word, _ := h.state()
	return serving(word)
}

func (h *healthServer) Check(ctx context.Context, req *healthpb.HealthCheckRequest) (*healthpb.HealthCheckResponse, error) {
	asked := time.Now().UnixMilli()
	// One read of the file: the answer and the record both come from it.
	word, delay := h.state()
	answer := serving(word)
	if req.GetService() != h.service {
		h.seen.write(map[string]any{"ms": asked, "sent": asked, "service": req.GetService(), "answer": "NOT_FOUND"})
		return nil, grpcstatus.Errorf(codes.NotFound, "no service %q", req.GetService())
	}
	if word == "SILENT" {
		// No answer: the door's timeout ends the check, and it resets the
		// stream or closes the connection.
		select {
		case <-ctx.Done():
		case <-time.After(30 * time.Second):
		}
		h.seen.write(map[string]any{"ms": asked, "sent": time.Now().UnixMilli(), "service": req.GetService(),
			"answer": "NONE"})
		return nil, grpcstatus.Error(codes.Unavailable, "this replica answers nothing")
	}
	stopped := word == "LAST"
	if stopped {
		// It stops serving now: every later check gets no answer, and its
		// access log streams see that it does not serve.
		next := filepath.Join(filepath.Dir(h.file), "."+filepath.Base(h.file)+".next")
		if err := os.WriteFile(next, []byte("SILENT\n"), 0o644); err != nil {
			log.Print(err)
		} else if err := os.Rename(next, h.file); err != nil {
			log.Print(err)
		}
	}
	time.Sleep(delay)
	h.seen.write(map[string]any{"ms": asked, "sent": time.Now().UnixMilli(), "service": req.GetService(),
		"answer": answer.String(), "stopped": stopped, "given_up": ctx.Err() != nil})
	return &healthpb.HealthCheckResponse{Status: answer}, nil
}

func driver(listen string, config *tls.Config, team, out, healthService, healthFile string) {
	if healthService == "" {
		log.Fatal("driver: --health-service is required")
	}
	config.NextProtos = []string{"h2"}
	// The door pings each connection every 3 s, up to 15 % later, with a
	// stream on it or none. grpc-go's server, by default, takes a PING
	// sooner than 5 minutes after the last as a strike unless it wrote
	// something since, and closes the connection with GOAWAY
	// ENHANCE_YOUR_CALM at the third (keepalive.EnforcementPolicy), which
	// would end an idle connection's access log stream. A driver must
	// accept the door's PINGs, so the stand-in does.
	server := grpc.NewServer(grpc.Creds(credentials.NewTLS(config)),
		grpc.KeepaliveEnforcementPolicy(keepalive.EnforcementPolicy{MinTime: time.Second, PermitWithoutStream: true}))
	health := &healthServer{service: healthService, file: healthFile, seen: &lines{path: filepath.Join(out, "health.jsonl")}}
	auth.RegisterAuthorizationServer(server, &authServer{team: team, checks: &lines{path: filepath.Join(out, "checks.jsonl")}})
	accesslog.RegisterAccessLogServiceServer(server, &logServer{team: team, entries: &lines{path: filepath.Join(out, "access.jsonl")}, health: health})
	healthpb.RegisterHealthServer(server, health)
	socket, err := net.Listen("tcp", listen)
	if err != nil {
		log.Fatal(err)
	}
	log.Printf("driver of %s on %s", team, listen)
	log.Fatal(server.Serve(socket))
}
