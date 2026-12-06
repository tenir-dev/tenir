// door-stub plays the session driver of the spike. It answers Envoy's
// external authorisation for two teams (one gRPC server each), receives
// Envoy's gRPC access log, and relays the Kubernetes API server's signing
// keys to Envoy. It creates no actor and calls no Substrate API: the check
// makes the actors beforehand, under the names this stub answers with.
package main

import (
	"context"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"regexp"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	corev3 "github.com/envoyproxy/go-control-plane/envoy/config/core/v3"
	alsv3 "github.com/envoyproxy/go-control-plane/envoy/service/accesslog/v3"
	authv3 "github.com/envoyproxy/go-control-plane/envoy/service/auth/v3"
	typev3 "github.com/envoyproxy/go-control-plane/envoy/type/v3"
	"google.golang.org/genproto/googleapis/rpc/status"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
)

const jwtNamespace = "envoy.filters.http.jwt_authn"

var sessionPattern = regexp.MustCompile(`^[A-Za-z0-9._-]{1,64}$`)

type counters struct {
	mu     sync.Mutex
	Authz  map[string]int `json:"authz"`
	Allow  map[string]int `json:"allowed"`
	Deny   map[string]int `json:"denied"`
	Access int            `json:"access_log_entries"`
	Starts int            `json:"access_log_starts"`
	Jwks   int64          `json:"jwks_fetches"`
}

var stats = &counters{Authz: map[string]int{}, Allow: map[string]int{}, Deny: map[string]int{}}

type authz struct {
	authv3.UnimplementedAuthorizationServer
	team  string
	allow map[string]bool
}

func jlog(kind string, fields map[string]any) {
	fields["kind"] = kind
	fields["at"] = time.Now().UTC().Format("15:04:05.000")
	b, _ := json.Marshal(fields)
	fmt.Println(string(b))
}

// caller names the calling identity from the verified token's claims: a Tenir
// workload, "team/workload", for an actor token, whose actor name is
// "<workload>--<suffix>", and "pod:namespace/account" for a service account.
func caller(payload map[string]any) (string, string) {
	sub, _ := payload["sub"].(string)
	switch {
	case strings.HasPrefix(sub, "actor/"):
		parts := strings.SplitN(strings.TrimPrefix(sub, "actor/"), "/", 2)
		if len(parts) != 2 {
			return "", sub
		}
		workload := parts[1]
		if i := strings.Index(workload, "--"); i >= 0 {
			workload = workload[:i]
		}
		return parts[0] + "/" + workload, sub
	case strings.HasPrefix(sub, "system:serviceaccount:"):
		parts := strings.SplitN(strings.TrimPrefix(sub, "system:serviceaccount:"), ":", 2)
		if len(parts) != 2 {
			return "", sub
		}
		return "pod:" + parts[0] + "/" + parts[1], sub
	}
	return "", sub
}

func deny(code typev3.StatusCode, why string) *authv3.CheckResponse {
	return &authv3.CheckResponse{
		Status: &status.Status{Code: int32(codes.PermissionDenied), Message: why},
		HttpResponse: &authv3.CheckResponse_DeniedResponse{DeniedResponse: &authv3.DeniedHttpResponse{
			Status: &typev3.HttpStatus{Code: code},
			Body:   why + "\n",
		}},
	}
}

func (a *authz) Check(ctx context.Context, req *authv3.CheckRequest) (*authv3.CheckResponse, error) {
	h := req.GetAttributes().GetRequest().GetHttp()
	headers := h.GetHeaders()
	path := h.GetPath()
	var payload map[string]any
	if md := req.GetAttributes().GetMetadataContext().GetFilterMetadata()[jwtNamespace]; md != nil {
		if p := md.GetFields()["jwt_payload"]; p != nil {
			payload = p.GetStructValue().AsMap()
		}
	}
	stats.mu.Lock()
	stats.Authz[a.team]++
	stats.mu.Unlock()
	who, sub := caller(payload)
	session := headers["tenir-session"]
	clientSent := headers["ate-target-actor"]
	fields := map[string]any{"team": a.team, "path": path, "sub": sub, "caller": who, "session": session,
		"client_sent_ate_target_actor": clientSent, "iss": payload["iss"], "aud": payload["aud"]}
	finish := func(resp *authv3.CheckResponse, decision string) (*authv3.CheckResponse, error) {
		fields["decision"] = decision
		jlog("authz", fields)
		stats.mu.Lock()
		if decision == "allow" {
			stats.Allow[a.team]++
		} else {
			stats.Deny[a.team]++
		}
		stats.mu.Unlock()
		return resp, nil
	}
	// /<team>/<agent>/...
	segs := strings.Split(strings.TrimPrefix(strings.SplitN(path, "?", 2)[0], "/"), "/")
	if len(segs) < 2 || segs[0] != a.team || segs[1] == "" {
		return finish(deny(typev3.StatusCode_NotFound, "no such agent"), "deny: path")
	}
	agent := segs[1]
	if who == "" {
		return finish(deny(typev3.StatusCode_Forbidden, "caller not understood"), "deny: caller")
	}
	if !a.allow[who] {
		return finish(deny(typev3.StatusCode_Forbidden, "caller "+who+" may not call "+a.team+"/"+agent), "deny: not a caller")
	}
	if !sessionPattern.MatchString(session) {
		return finish(deny(typev3.StatusCode_BadRequest, "a request needs a Tenir-Session header of 1 to 64 letters, digits, . _ -"), "deny: session")
	}
	sum := sha256.Sum256([]byte(who + "|" + session))
	target := fmt.Sprintf("%s/%s--%s", a.team, agent, hex.EncodeToString(sum[:])[:8])
	fields["target"] = target
	return finish(&authv3.CheckResponse{
		Status: &status.Status{Code: int32(codes.OK)},
		HttpResponse: &authv3.CheckResponse_OkResponse{OkResponse: &authv3.OkHttpResponse{
			Headers: []*corev3.HeaderValueOption{{
				Header:       &corev3.HeaderValue{Key: "ate-target-actor", Value: target},
				AppendAction: corev3.HeaderValueOption_OVERWRITE_IF_EXISTS_OR_ADD,
			}},
		}},
	}, "allow")
}

type als struct {
	alsv3.UnimplementedAccessLogServiceServer
}

func (s *als) StreamAccessLogs(stream alsv3.AccessLogService_StreamAccessLogsServer) error {
	for {
		msg, err := stream.Recv()
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		for _, e := range msg.GetHttpLogs().GetLogEntry() {
			req, resp, common := e.GetRequest(), e.GetResponse(), e.GetCommonProperties()
			rh := req.GetRequestHeaders()
			fields := map[string]any{
				"path": req.GetPath(), "method": req.GetRequestMethod().String(),
				"status": resp.GetResponseCode().GetValue(), "session": rh["tenir-session"],
				"target": rh["ate-target-actor"], "request_id": req.GetRequestId(),
				"flags": resp.GetResponseCodeDetails(), "bytes_out": resp.GetResponseBodyBytes(),
			}
			if t := common.GetTimeToLastDownstreamTxByte(); t != nil {
				fields["to_last_downstream_tx_ms"] = t.AsDuration().Milliseconds()
			}
			if t := common.GetTimeToFirstUpstreamRxByte(); t != nil {
				fields["to_first_upstream_rx_ms"] = t.AsDuration().Milliseconds()
			}
			fields["upstream_cluster"] = common.GetUpstreamCluster()
			fields["start_time"] = common.GetStartTime().AsTime().Format("15:04:05.000")
			jlog("access", fields)
			stats.mu.Lock()
			stats.Access++
			stats.mu.Unlock()
		}
	}
}

func listen(addr string, register func(*grpc.Server)) {
	l, err := net.Listen("tcp", addr)
	if err != nil {
		log.Fatal(err)
	}
	s := grpc.NewServer()
	register(s)
	go func() { log.Fatal(s.Serve(l)) }()
	log.Println("grpc listening on", addr)
}

func allowSet(env string) map[string]bool {
	m := map[string]bool{}
	for _, v := range strings.Split(os.Getenv(env), ",") {
		if v = strings.TrimSpace(v); v != "" {
			m[v] = true
		}
	}
	return m
}

// relay fetches the API server's signing keys with this pod's own token, as
// the session driver does for the door, since Envoy sends no token of its own.
func relay(w http.ResponseWriter, r *http.Request) {
	const dir = "/var/run/secrets/kubernetes.io/serviceaccount/"
	token, err := os.ReadFile(dir + "token")
	if err != nil {
		http.Error(w, err.Error(), 500)
		return
	}
	ca, _ := os.ReadFile(dir + "ca.crt")
	pool := x509.NewCertPool()
	pool.AppendCertsFromPEM(ca)
	c := &http.Client{Timeout: 10 * time.Second, Transport: &http.Transport{TLSClientConfig: &tls.Config{RootCAs: pool}}}
	req, _ := http.NewRequest("GET", "https://kubernetes.default.svc/openid/v1/jwks", nil)
	req.Header.Set("Authorization", "Bearer "+strings.TrimSpace(string(token)))
	resp, err := c.Do(req)
	if err != nil {
		http.Error(w, err.Error(), 502)
		return
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(resp.Body)
	atomic.AddInt64(&stats.Jwks, 1)
	jlog("jwks", map[string]any{"status": resp.StatusCode, "bytes": len(body)})
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(resp.StatusCode)
	_, _ = w.Write(body)
}

func main() {
	growth := &authz{team: "growth", allow: allowSet("ALLOW_GROWTH")}
	support := &authz{team: "support", allow: allowSet("ALLOW_SUPPORT")}
	listen("127.0.0.1:9011", func(s *grpc.Server) { authv3.RegisterAuthorizationServer(s, growth) })
	listen("127.0.0.1:9012", func(s *grpc.Server) { authv3.RegisterAuthorizationServer(s, support) })
	listen("127.0.0.1:9002", func(s *grpc.Server) { alsv3.RegisterAccessLogServiceServer(s, &als{}) })
	mux := http.NewServeMux()
	mux.HandleFunc("/k8s/jwks", relay)
	mux.HandleFunc("/state", func(w http.ResponseWriter, r *http.Request) {
		stats.mu.Lock()
		defer stats.mu.Unlock()
		_ = json.NewEncoder(w).Encode(map[string]any{"counters": stats, "allow_growth": growth.allow, "allow_support": support.allow})
	})
	log.Println("http listening on 127.0.0.1:9003")
	log.Fatal(http.ListenAndServe("127.0.0.1:9003", mux))
}
