// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"context"
	"crypto"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/json"
	"encoding/pem"
	"fmt"
	"io"
	"math/big"
	"net"
	"net/http"
	"path/filepath"
	"strings"
	"time"
)

const (
	doorHost = "door.tenir-models.svc"
	audience = "https://door.tenir-models.svc"
	// The door's second name, for tasks and agents.
	workloadsHost = "workloads.tenir-models.svc"
	// Agent Substrate's issuer of the tokens of runs and sessions.
	idpHost   = "idp.ate-system.svc"
	idpIssuer = "https://" + idpHost
	issuer    = "https://kubernetes.default.svc.cluster.local"
)

// A version of a model, with the stand-ins of its router and its two pods.
type version struct {
	model, id string
	router    *router
	pods      []*pod
}

func (v *version) name() string { return v.model + "-" + v.id }

// The world is what the door talks to and the ways to talk to the door.
type world struct {
	door       *rendered
	dir, out   string
	native     string
	names      names
	resolvConf string
	pki        *pki
	versions   []*version
	keys       *http.Server
	key        *rsa.PrivateKey
	stranger   *rsa.PrivateKey
	// The key of Agent Substrate's issuer, and the issuer.
	idpKey *rsa.PrivateKey
	idp    *http.Server
	// A client that trusts what the egress gateway trusts of the cluster.
	gateway *http.Client
	client  *http.Client
	client2 *http.Client
	// The ports of the door, its status and its keys. This machine's own
	// may be taken when Envoy runs outside a container.
	https, statusPort, keysPort int
}

type pki struct {
	pool                    *x509.CertPool
	servingCert, servingKey []byte
	// The certificate that cert-manager puts in its place later.
	renewedCert, renewedKey []byte
	router                  tls.Certificate
	// The authority that gives each Service of the cluster its certificate,
	// the door's from it, with its key in one file, and the issuer's.
	services     *x509.CertPool
	servicesCert []byte
	workloads    []byte
	idp          tls.Certificate
}

// anAuthority is a certificate that signs others, with its key.
func anAuthority(name string) (*x509.Certificate, *ecdsa.PrivateKey, error) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return nil, nil, err
	}
	authority := &x509.Certificate{
		SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: name},
		NotBefore: time.Now().Add(-time.Hour), NotAfter: time.Now().Add(24 * time.Hour),
		IsCA: true, BasicConstraintsValid: true, KeyUsage: x509.KeyUsageCertSign,
	}
	der, err := x509.CreateCertificate(rand.Reader, authority, authority, &key.PublicKey, key)
	if err != nil {
		return nil, nil, err
	}
	authority, err = x509.ParseCertificate(der)
	return authority, key, err
}

func newPKI() (*pki, error) {
	authority, root, err := anAuthority("Tenir models door")
	if err != nil {
		return nil, err
	}
	leaf := func(names []string, parent *x509.Certificate, signer *ecdsa.PrivateKey) (cert, key []byte, err error) {
		own, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
		if err != nil {
			return nil, nil, err
		}
		if signer == nil {
			signer = own
		}
		template := &x509.Certificate{
			SerialNumber: big.NewInt(time.Now().UnixNano()), Subject: pkix.Name{CommonName: names[0]}, DNSNames: names,
			NotBefore: time.Now().Add(-time.Hour), NotAfter: time.Now().Add(24 * time.Hour),
			KeyUsage: x509.KeyUsageDigitalSignature, ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
		}
		if parent == nil {
			parent = template
		}
		der, err := x509.CreateCertificate(rand.Reader, template, parent, &own.PublicKey, signer)
		if err != nil {
			return nil, nil, err
		}
		private, err := x509.MarshalPKCS8PrivateKey(own)
		if err != nil {
			return nil, nil, err
		}
		return pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}),
			pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: private}), nil
	}
	p := &pki{pool: x509.NewCertPool()}
	p.pool.AddCert(authority)
	if p.servingCert, p.servingKey, err = leaf([]string{doorHost}, authority, root); err != nil {
		return nil, err
	}
	if p.renewedCert, p.renewedKey, err = leaf([]string{doorHost}, authority, root); err != nil {
		return nil, err
	}
	// A router signs its own certificate, which nothing can verify.
	cert, key, err := leaf([]string{"router"}, nil, nil)
	if err != nil {
		return nil, err
	}
	if p.router, err = tls.X509KeyPair(cert, key); err != nil {
		return nil, err
	}
	services, signer, err := anAuthority("servicedns")
	if err != nil {
		return nil, err
	}
	p.services = x509.NewCertPool()
	p.services.AddCert(services)
	p.servicesCert = pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: services.Raw})
	// It names every Service in front of the door's pods, the first name too.
	if cert, key, err = leaf([]string{doorHost, "door-status.tenir-models.svc", workloadsHost}, services, signer); err != nil {
		return nil, err
	}
	p.workloads = append(key, cert...)
	if cert, key, err = leaf([]string{idpHost}, services, signer); err != nil {
		return nil, err
	}
	p.idp, err = tls.X509KeyPair(cert, key)
	return p, err
}

func encode(b []byte) string { return base64.RawURLEncoding.EncodeToString(b) }

// token is a service account's token, as the API server signs it.
func (w *world) token(key *rsa.PrivateKey, subject, audience string, left time.Duration) string {
	return signed(key, issuer, subject, audience, left)
}

func signed(key *rsa.PrivateKey, issuer, subject, audience string, left time.Duration) string {
	header, _ := json.Marshal(object{"alg": "RS256", "kid": "one", "typ": "JWT"})
	claims, _ := json.Marshal(object{
		"iss": issuer, "aud": []string{audience}, "sub": subject,
		"iat": time.Now().Add(-time.Hour).Unix(), "exp": time.Now().Add(left).Unix(),
	})
	signed := encode(header) + "." + encode(claims)
	sum := sha256.Sum256([]byte(signed))
	signature, err := rsa.SignPKCS1v15(rand.Reader, key, crypto.SHA256, sum[:])
	if err != nil {
		panic(err)
	}
	return signed + "." + encode(signature)
}

func (w *world) pod(namespace, account string) string {
	return w.token(w.key, "system:serviceaccount:"+namespace+":"+account, audience, time.Hour)
}

// keySet is what an issuer publishes of its key.
func keySet(key *rsa.PrivateKey) []byte {
	set, _ := json.Marshal(object{"keys": []object{{
		"kty": "RSA", "alg": "RS256", "use": "sig", "kid": "one",
		"n": encode(key.N.Bytes()), "e": encode(big.NewInt(int64(key.E)).Bytes()),
	}}})
	return set
}

// serveKeys stands in for the key relay, which the agents' door is tried with.
func (w *world) serveKeys() error {
	set := keySet(w.key)
	listen, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", w.keysPort))
	if err != nil {
		return err
	}
	mux := http.NewServeMux()
	mux.HandleFunc("/k8s/jwks", func(out http.ResponseWriter, _ *http.Request) { _, _ = out.Write(set) })
	w.keys = &http.Server{Handler: mux, ReadHeaderTimeout: 5 * time.Second}
	go func() { _ = w.keys.Serve(listen) }()
	return nil
}

func newWorld(door *rendered, dir, out, native string) (*world, error) {
	w := &world{door: door, dir: dir, out: out, native: native, https: 8443, statusPort: 8090, keysPort: 9002}
	if native != "" {
		w.https, w.statusPort, w.keysPort = 28443, 28090, 29002
	}
	var err error
	if w.pki, err = newPKI(); err != nil {
		return nil, err
	}
	for _, key := range []**rsa.PrivateKey{&w.key, &w.stranger, &w.idpKey} {
		if *key, err = rsa.GenerateKey(rand.Reader, 2048); err != nil {
			return nil, err
		}
	}
	if err := w.serveKeys(); err != nil {
		return nil, err
	}
	for i, v := range []*version{
		{model: "support-assistant", id: "5e4673b0"},
		{model: "support-assistant", id: "fa78ff25"},
		{model: "triage", id: "9667cf89"},
	} {
		// In a container each has an address of its own and the ports of a
		// cluster. Outside one, this machine has one address.
		router, health := fmt.Sprintf("127.0.2.%d:9002", i+1), fmt.Sprintf("127.0.2.%d:9003", i+1)
		if native != "" {
			router, health = fmt.Sprintf("127.0.0.1:%d", 29100+10*i), fmt.Sprintf("127.0.0.1:%d", 29101+10*i)
		}
		if v.router, err = newRouter(router, health, w.pki.router); err != nil {
			return nil, err
		}
		for n := range 2 {
			address := fmt.Sprintf("127.0.1.%d:8000", 10*i+n+1)
			if native != "" {
				address = fmt.Sprintf("127.0.0.1:%d", 29105+10*i+n)
			}
			p := &pod{version: v.id, name: fmt.Sprintf("pod-%d", n), address: address}
			if err := p.start(); err != nil {
				return nil, err
			}
			v.pods = append(v.pods, p)
		}
		v.router.pick = v.pods[0].address
		w.versions = append(w.versions, v)
	}
	w.name(w.versions...)
	w.resolvConf = filepath.Join(dir, "resolv.conf")
	if err := w.names.serve(w.resolvConf); err != nil {
		return nil, err
	}
	dial := func(ctx context.Context, _, _ string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, "tcp", fmt.Sprintf("127.0.0.1:%d", w.https))
	}
	trust := func() *tls.Config { return &tls.Config{RootCAs: w.pki.pool, MinVersion: tls.VersionTLS12} }
	w.client = &http.Client{Transport: &http.Transport{DialContext: dial, TLSClientConfig: trust(), TLSNextProto: map[string]func(string, *tls.Conn) http.RoundTripper{}}}
	w.client2 = &http.Client{Transport: &http.Transport{DialContext: dial, TLSClientConfig: trust(), ForceAttemptHTTP2: true}}
	w.gateway = &http.Client{Transport: &http.Transport{DialContext: dial, TLSClientConfig: &tls.Config{RootCAs: w.pki.services, MinVersion: tls.VersionTLS12}, ForceAttemptHTTP2: true}}
	return w, nil
}

// name sets what the cluster's DNS answers: each router's name, and each ready
// pod of the versions given.
func (w *world) name(ready ...*version) {
	services := map[string][]string{idpHost: {idpAddress}}
	add := func(service, at string) {
		address, _, _ := net.SplitHostPort(at)
		services[service+".tenir-models-support.svc"] = append(services[service+".tenir-models-support.svc"], address)
	}
	for _, v := range w.versions {
		add(v.name()+"-router", v.router.questions.address)
	}
	for _, v := range ready {
		for _, p := range v.pods {
			add(v.name()+"-pods", p.address)
		}
	}
	w.names.set(services)
}

// files is the door's files as this run can use them: as rendered in a
// container, and otherwise with this machine's addresses and ports.
func (w *world) files() (*files, error) {
	f, err := w.door.parse()
	if err != nil || w.native == "" {
		return f, err
	}
	ports := map[int]int{8443: w.https, 8081: 28081, 8082: 28082, 8090: w.statusPort, 9002: w.keysPort}
	for _, file := range []object{f.bootstrap, f.clusters} {
		walk(file, func(o object) {
			if port, ok := o["port_value"].(int); ok && o["address"] != nil && ports[port] != 0 {
				o["port_value"] = ports[port]
			}
		})
	}
	walk(f.bootstrap, func(o object) {
		if uri, ok := o["uri"].(string); ok {
			o["uri"] = strings.Replace(uri, ":9002", fmt.Sprintf(":%d", w.keysPort), 1)
		}
	})
	for _, cluster := range at(f.bootstrap, "static_resources", "clusters").([]any) {
		if cluster := cluster.(object); cluster["name"] == "idp" {
			local(cluster, []any{object{"endpoint": object{"address": object{"socket_address": object{"address": "127.0.0.1", "port_value": idpNativePort}}}}})
		}
	}
	// The container's memory is not there to be read.
	overload := f.bootstrap["overload_manager"].(object)
	overload["resource_monitors"] = overload["resource_monitors"].([]any)[:1]
	delete(overload, "actions")
	delete(overload, "loadshed_points")
	endpoint := func(address string, health int) object {
		host, port, _ := net.SplitHostPort(address)
		var number int
		_, _ = fmt.Sscan(port, &number)
		e := object{"address": object{"socket_address": object{"address": host, "port_value": number}}}
		if health != 0 {
			e["health_check_config"] = object{"port_value": health}
		}
		return object{"endpoint": e}
	}
	for _, v := range w.versions {
		f.each(v.name()+"/pods", func(cluster object) {
			var all []any
			for _, p := range v.pods {
				all = append(all, endpoint(p.address, 0))
			}
			local(cluster, all)
		})
		f.each(v.name()+"/router", func(cluster object) {
			var health int
			_, port, _ := net.SplitHostPort(v.router.health.address)
			_, _ = fmt.Sscan(port, &health)
			local(cluster, []any{endpoint(v.router.questions.address, health)})
		})
	}
	return f, nil
}

func local(cluster object, endpoints []any) {
	cluster["type"] = "STATIC"
	delete(cluster, "dns_refresh_rate")
	at(cluster, "load_assignment", "endpoints", 0).(object)["lb_endpoints"] = endpoints
}

func (w *world) localPaths(dir string, text []byte) []byte {
	return []byte(strings.NewReplacer(
		"/etc/door-routes", filepath.Join(dir, "etc/door-routes"),
		"/etc/door", filepath.Join(dir, "etc/door"),
		"/run/door/admin/admin.sock", "admin.sock",
		"/run/door", filepath.Join(dir, "run/door"),
	).Replace(string(text)))
}

// status asks the door's status listener.
func (w *world) status(path string) (int, string) {
	client := http.Client{Timeout: 5 * time.Second}
	res, err := client.Get(fmt.Sprintf("http://127.0.0.1:%d%s", w.statusPort, path))
	if err != nil {
		return 0, err.Error()
	}
	defer res.Body.Close()
	body, _ := io.ReadAll(res.Body)
	return res.StatusCode, string(body)
}
