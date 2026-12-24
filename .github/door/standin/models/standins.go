// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"context"
	"crypto/tls"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	core "github.com/envoyproxy/go-control-plane/envoy/config/core/v3"
	extproc "github.com/envoyproxy/go-control-plane/envoy/service/ext_proc/v3"
	typev3 "github.com/envoyproxy/go-control-plane/envoy/type/v3"
	"google.golang.org/grpc"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/protobuf/types/known/structpb"
)

// A gate is a TCP address that can die, freeze and come back. While it is
// frozen its connections stay open and carry nothing, as those of a process
// that was stopped do.
type gate struct {
	address string
	to      string

	mu     sync.Mutex
	thaw   *sync.Cond
	frozen bool
	listen net.Listener
	open   map[net.Conn]bool
}

func newGate(address, to string) (*gate, error) {
	g := &gate{address: address, to: to, open: map[net.Conn]bool{}}
	g.thaw = sync.NewCond(&g.mu)
	return g, g.back()
}

func (g *gate) back() error {
	listen, err := net.Listen("tcp", g.address)
	if err != nil {
		return err
	}
	g.mu.Lock()
	g.listen = listen
	g.mu.Unlock()
	go func() {
		for {
			conn, err := listen.Accept()
			if err != nil {
				return
			}
			go g.carry(conn)
		}
	}()
	return nil
}

func (g *gate) carry(near net.Conn) {
	far, err := net.Dial("tcp", g.to)
	if err != nil {
		near.Close()
		return
	}
	g.mu.Lock()
	g.open[near], g.open[far] = true, true
	g.mu.Unlock()
	copyThrough := func(to, from net.Conn) {
		buffer := make([]byte, 32*1024)
		for {
			n, err := from.Read(buffer)
			g.mu.Lock()
			for g.frozen {
				g.thaw.Wait()
			}
			g.mu.Unlock()
			if n > 0 {
				if _, werr := to.Write(buffer[:n]); werr != nil {
					err = werr
				}
			}
			if err != nil {
				break
			}
		}
		near.Close()
		far.Close()
		g.mu.Lock()
		delete(g.open, near)
		delete(g.open, far)
		g.mu.Unlock()
	}
	go copyThrough(far, near)
	copyThrough(near, far)
}

func (g *gate) die() {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.listen.Close()
	for conn := range g.open {
		conn.Close()
	}
}

func (g *gate) freeze(on bool) {
	g.mu.Lock()
	g.frozen = on
	g.mu.Unlock()
	g.thaw.Broadcast()
}

// A question is what the door asked a router about one request.
type question struct {
	headers map[string]string
	body    string
}

// A router stands in for a version's llm-d router. It reads the whole
// request, names one pod in the request's headers and in Envoy's metadata, as
// llm-d's does, and asks Envoy to pick the route again, as llm-d's does.
type router struct {
	extproc.UnimplementedExternalProcessorServer
	grpc_health_v1.UnimplementedHealthServer

	questions *gate
	health    *gate

	mu       sync.Mutex
	pick     string
	refusal  *extproc.ImmediateResponse
	hold     time.Duration
	stopping bool
	reclass  string
	asked    []question
	// Every stream that the door opened, whatever it then sent on it, and
	// those on which it said how the answer began.
	streams, heard atomic.Int64
}

func newRouter(address, health string, cert tls.Certificate) (*router, error) {
	r := &router{}
	// The servers are registered before a gate leads to them.
	questions := grpc.NewServer(grpc.Creds(credentials.NewServerTLSFromCert(&cert)))
	extproc.RegisterExternalProcessorServer(questions, r)
	at, err := listenAndServe(questions)
	if err != nil {
		return nil, err
	}
	if r.questions, err = newGate(address, at); err != nil {
		return nil, err
	}
	checks := grpc.NewServer()
	grpc_health_v1.RegisterHealthServer(checks, r)
	if at, err = listenAndServe(checks); err != nil {
		return nil, err
	}
	r.health, err = newGate(health, at)
	return r, err
}

func listenAndServe(server *grpc.Server) (string, error) {
	listen, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return "", err
	}
	go func() { _ = server.Serve(listen) }()
	return listen.Addr().String(), nil
}

func (r *router) Check(_ context.Context, q *grpc_health_v1.HealthCheckRequest) (*grpc_health_v1.HealthCheckResponse, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	status := grpc_health_v1.HealthCheckResponse_SERVING
	if r.stopping || q.Service != "readiness" {
		status = grpc_health_v1.HealthCheckResponse_NOT_SERVING
	}
	return &grpc_health_v1.HealthCheckResponse{Status: status}, nil
}

func (r *router) Process(stream extproc.ExternalProcessor_ProcessServer) error {
	r.streams.Add(1)
	headers := map[string]string{}
	var body []byte
	answer := func() error {
		r.mu.Lock()
		r.asked = append(r.asked, question{headers, string(body)})
		pick, refusal, hold, reclass := r.pick, r.refusal, r.hold, r.reclass
		r.mu.Unlock()
		select {
		case <-time.After(hold):
		case <-stream.Context().Done():
			return stream.Context().Err()
		}
		if refusal != nil {
			return stream.Send(&extproc.ProcessingResponse{Response: &extproc.ProcessingResponse_ImmediateResponse{ImmediateResponse: refusal}})
		}
		choice, err := structpb.NewStruct(map[string]any{"envoy.lb": map[string]any{"x-gateway-destination-endpoint": pick}})
		if err != nil {
			return err
		}
		set := func(name, value string) *core.HeaderValueOption {
			return &core.HeaderValueOption{
				Header:       &core.HeaderValue{Key: name, RawValue: []byte(value)},
				AppendAction: core.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD,
			}
		}
		changes := []*core.HeaderValueOption{
			set("x-gateway-destination-endpoint", pick),
			set("content-length", fmt.Sprint(len(body))),
		}
		if reclass != "" {
			changes = append(changes, set("tenir-class", reclass))
		}
		if err := stream.Send(&extproc.ProcessingResponse{
			DynamicMetadata: choice,
			Response: &extproc.ProcessingResponse_RequestHeaders{RequestHeaders: &extproc.HeadersResponse{Response: &extproc.CommonResponse{
				ClearRouteCache: true,
				HeaderMutation:  &extproc.HeaderMutation{SetHeaders: changes},
			}}},
		}); err != nil {
			return err
		}
		// In pieces, as llm-d's does.
		for {
			piece := body[:min(len(body), 62_000)]
			body = body[len(piece):]
			if err := stream.Send(&extproc.ProcessingResponse{Response: &extproc.ProcessingResponse_RequestBody{RequestBody: streamed(piece, len(body) == 0)}}); err != nil {
				return err
			}
			if len(body) == 0 {
				return nil
			}
		}
	}
	for {
		in, err := stream.Recv()
		if err != nil {
			return nil
		}
		var out *extproc.ProcessingResponse
		switch in := in.Request.(type) {
		case *extproc.ProcessingRequest_RequestHeaders:
			for _, h := range in.RequestHeaders.Headers.Headers {
				headers[h.Key] = string(h.RawValue)
			}
		case *extproc.ProcessingRequest_RequestBody:
			body = append(body, in.RequestBody.Body...)
			if in.RequestBody.EndOfStream {
				if err := answer(); err != nil {
					return err
				}
			}
		case *extproc.ProcessingRequest_RequestTrailers:
			out = &extproc.ProcessingResponse{Response: &extproc.ProcessingResponse_RequestTrailers{RequestTrailers: &extproc.TrailersResponse{}}}
		case *extproc.ProcessingRequest_ResponseHeaders:
			r.heard.Add(1)
			out = &extproc.ProcessingResponse{Response: &extproc.ProcessingResponse_ResponseHeaders{ResponseHeaders: &extproc.HeadersResponse{Response: &extproc.CommonResponse{
				HeaderMutation: &extproc.HeaderMutation{SetHeaders: []*core.HeaderValueOption{{
					Header: &core.HeaderValue{Key: "x-went-into-resp-headers", RawValue: []byte("true")},
				}}},
			}}}}
		case *extproc.ProcessingRequest_ResponseBody:
			out = &extproc.ProcessingResponse{Response: &extproc.ProcessingResponse_ResponseBody{
				ResponseBody: streamed(in.ResponseBody.Body, in.ResponseBody.EndOfStream)}}
		case *extproc.ProcessingRequest_ResponseTrailers:
			out = &extproc.ProcessingResponse{Response: &extproc.ProcessingResponse_ResponseTrailers{ResponseTrailers: &extproc.TrailersResponse{}}}
		}
		if out != nil {
			if err := stream.Send(out); err != nil {
				return err
			}
		}
	}
}

func streamed(body []byte, end bool) *extproc.BodyResponse {
	return &extproc.BodyResponse{Response: &extproc.CommonResponse{BodyMutation: &extproc.BodyMutation{
		Mutation: &extproc.BodyMutation_StreamedResponse{StreamedResponse: &extproc.StreamedBodyResponse{Body: body, EndOfStream: end}},
	}}}
}

func refuse(code typev3.StatusCode, body string) *extproc.ImmediateResponse {
	return &extproc.ImmediateResponse{Status: &typev3.HttpStatus{Code: code}, Body: []byte(body)}
}

// set changes how the router answers from now on.
func (r *router) set(change func(*router)) {
	r.mu.Lock()
	defer r.mu.Unlock()
	change(r)
}

func (r *router) count() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.asked)
}

func (r *router) last() question {
	r.mu.Lock()
	defer r.mu.Unlock()
	if len(r.asked) == 0 {
		return question{headers: map[string]string{}}
	}
	return r.asked[len(r.asked)-1]
}

// A pod stands in for a model's server. It says which version and pod it is
// and what reached it, and does as the request's header x-test-pod says:
//
//	stream:<n>  n events, one each second
//	break       two events, and then its connection closed
//	fail        its own 500, with a body of its own
//	silent      nothing for ten seconds
type pod struct {
	version, name, address string
	server                 *http.Server
	calls                  atomic.Int64
}

const answerCanary = "ANSWER-CANARY"

func (p *pod) start() error {
	listen, err := net.Listen("tcp", p.address)
	if err != nil {
		return err
	}
	p.server = &http.Server{Handler: p, ReadHeaderTimeout: 5 * time.Second}
	go func() { _ = p.server.Serve(listen) }()
	return nil
}

func (p *pod) stop() { _ = p.server.Close() }

func (p *pod) ServeHTTP(w http.ResponseWriter, req *http.Request) {
	p.calls.Add(1)
	body, _ := io.ReadAll(req.Body)
	headers := map[string]string{}
	for name, values := range req.Header {
		headers[strings.ToLower(name)] = strings.Join(values, ",")
	}
	how, n, _ := strings.Cut(req.Header.Get("x-test-pod"), ":")
	w.Header().Set("x-gateway-destination-endpoint-served", p.address)
	switch how {
	case "stream", "break":
		w.Header().Set("content-type", "text/event-stream")
		count := 2
		_, _ = fmt.Sscan(n, &count)
		for i := range count {
			if i > 0 && how == "stream" {
				time.Sleep(time.Second)
			}
			fmt.Fprintf(w, "data: %s %d\n\n", answerCanary, i)
			w.(http.Flusher).Flush()
		}
		if how == "break" {
			time.Sleep(200 * time.Millisecond)
			panic(http.ErrAbortHandler)
		}
		return
	case "fail":
		w.WriteHeader(http.StatusInternalServerError)
		fmt.Fprint(w, "the server's own words")
		return
	case "silent":
		time.Sleep(10 * time.Second)
	}
	w.Header().Set("content-type", "application/json")
	_ = json.NewEncoder(w).Encode(reached{p.version, p.name, req.Method, req.URL.RequestURI(), headers, string(body), answerCanary})
}

// What reached a pod, as it answers.
type reached struct {
	Version, Pod, Method, Path string
	Headers                    map[string]string
	Body, Answer               string
}
