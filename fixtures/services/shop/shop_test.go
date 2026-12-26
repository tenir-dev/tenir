// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"strings"
	"syscall"
	"testing"
	"time"
)

const asJSON = "application/json"

// set reads settings as the shop does at its start.
func set(t *testing.T, env map[string]string) settings {
	t.Helper()
	got, err := read(func(name string) string { return env[name] })
	if err != nil {
		t.Fatal(err)
	}
	return got
}

func start(t *testing.T, s *shop) string {
	t.Helper()
	server := httptest.NewServer(s)
	t.Cleanup(server.Close)
	return server.URL
}

type got struct {
	status  int
	headers http.Header
	body    map[string]any
	text    string
}

func ask(t *testing.T, method, address, kind, body string) got {
	t.Helper()
	request, err := http.NewRequest(method, address, strings.NewReader(body))
	if err != nil {
		t.Fatal(err)
	}
	if kind != "" {
		request.Header.Set("Content-Type", kind)
	}
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	text, err := io.ReadAll(response.Body)
	if err != nil {
		t.Fatal(err)
	}
	answer := got{status: response.StatusCode, headers: response.Header, text: string(text)}
	_ = json.Unmarshal(text, &answer.body)
	return answer
}

func get(t *testing.T, address string) got {
	t.Helper()
	return ask(t, http.MethodGet, address, "", "")
}

func (g got) is(t *testing.T, status int) got {
	t.Helper()
	if g.status != status {
		t.Fatalf("status %d, want %d: %s", g.status, status, g.text)
	}
	return g
}

func TestBrowseSaysWhoAnswered(t *testing.T) {
	shop := newShop(set(t, map[string]string{"VERSION": "2.0"}))
	address := start(t, shop)
	answer := get(t, address+"/browse").is(t, 200)
	if answer.body["version"] != "2.0" || answer.body["copy"] != shop.copy {
		t.Errorf("the answer is %s", answer.text)
	}
}

func TestEveryAnswerNamesItsVersionAndCopy(t *testing.T) {
	shop := newShop(set(t, map[string]string{"VERSION": "2.0"}))
	address := start(t, shop)
	for _, path := range []string{"/healthz", "/browse", "/pay", "/nothing-here"} {
		answer := get(t, address+path)
		if answer.headers.Get("Shop-Version") != "2.0" || answer.headers.Get("Shop-Copy") != shop.copy {
			t.Errorf("%s: the headers are %v", path, answer.headers)
		}
	}
}

func TestEachPartHasItsOwnPaths(t *testing.T) {
	address := start(t, newShop(set(t, nil)))
	get(t, address+"/order").is(t, 404)
	get(t, address+"/fault/now").is(t, 404)
	if allow := get(t, address+"/pay").is(t, 405).headers.Get("Allow"); allow != "POST" {
		t.Errorf("Allow is %q", allow)
	}
	ask(t, "POST", address+"/browse", "", "").is(t, 405)
	address = start(t, newShop(set(t, map[string]string{"ROLE": "cart", "CHECKOUT": "http://checkout"})))
	get(t, address+"/browse").is(t, 404)
	get(t, address+"/healthz").is(t, 200)
}

// bank stands in for the bank, and keeps what it is sent.
func bank(t *testing.T) (address string, trusts *x509.CertPool, sent <-chan string) {
	t.Helper()
	server := httptest.NewUnstartedServer(nil)
	server.StartTLS()
	certificate := server.TLS.Certificates[0]
	trusts = x509.NewCertPool()
	trusts.AddCert(server.Certificate())
	server.Close()
	listener, err := tls.Listen("tcp", "127.0.0.1:0", &tls.Config{Certificates: []tls.Certificate{certificate}})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { listener.Close() })
	all := make(chan string, 8)
	go func() {
		for {
			connection, err := listener.Accept()
			if err != nil {
				return
			}
			text, _ := io.ReadAll(connection)
			connection.Close()
			all <- string(text)
		}
	}()
	return listener.Addr().String(), trusts, all
}

func TestPayReachesTheBankAndSendsItNothing(t *testing.T) {
	host, trusts, sent := bank(t)
	shop := newShop(set(t, map[string]string{"PAY_HOST": host, "PAY_KEY": "not-a-real-key"}))
	shop.dialer.Config = &tls.Config{RootCAs: trusts}
	address := start(t, shop)
	for _, kind := range []string{asJSON, "application/json; charset=utf-8"} {
		answer := ask(t, "POST", address+"/pay", kind, `{"order": "test-0001"}`).is(t, 200)
		if answer.body["paid"] != true || answer.body["order"] != "test-0001" {
			t.Errorf("the answer is %s", answer.text)
		}
		if strings.Contains(answer.text, "not-a-real-key") {
			t.Errorf("the answer has the key: %s", answer.text)
		}
		select {
		case text := <-sent:
			if text != "" {
				t.Errorf("the bank was sent %q", text)
			}
		case <-time.After(5 * time.Second):
			t.Fatal("the bank was not reached")
		}
	}
}

func TestPayRefusesWhatItCannotTake(t *testing.T) {
	const order = `{"order": "test-0001"}`
	host, _, _ := bank(t)
	whole := map[string]string{"PAY_HOST": host, "PAY_KEY": "not-a-real-key"}
	for _, c := range []struct {
		name       string
		env        map[string]string
		kind, body string
		status     int
	}{
		{"no type", whole, "", order, 415},
		{"another type", whole, "text/plain", order, 415},
		{"no JSON", whole, asJSON, "order", 400},
		{"no order", whole, asJSON, "{}", 400},
		{"no key", map[string]string{"PAY_HOST": host}, asJSON, order, 503},
		{"no host", map[string]string{"PAY_KEY": "not-a-real-key"}, asJSON, order, 503},
		// The stand-in's certificate is one that nobody trusts here.
		{"a host that is not who it says", whole, asJSON, order, 502},
	} {
		t.Run(c.name, func(t *testing.T) {
			address := start(t, newShop(set(t, c.env)))
			ask(t, "POST", address+"/pay", c.kind, c.body).is(t, c.status)
		})
	}
}

func TestACartPassesTheCheckoutsAnswerOn(t *testing.T) {
	checkout := start(t, newShop(set(t, map[string]string{"VERSION": "1.0"})))
	env := map[string]string{"ROLE": "cart", "CHECKOUT": checkout, "VERSION": "7.0"}
	answer := get(t, start(t, newShop(set(t, env)))+"/order").is(t, 200)
	if answer.body["version"] != "1.0" || answer.headers.Get("Shop-Version") != "7.0" {
		t.Errorf("the answer is %s with the headers %v", answer.text, answer.headers)
	}

	wrong := start(t, newShop(set(t, map[string]string{"WRONG_ANSWERS": "status"})))
	env["CHECKOUT"] = wrong
	get(t, start(t, newShop(set(t, env)))+"/order").is(t, 500)

	gone := httptest.NewServer(nil)
	gone.Close()
	env["CHECKOUT"] = gone.URL
	get(t, start(t, newShop(set(t, env)))+"/order").is(t, 502)
}

func TestSlowToStart(t *testing.T) {
	shop := newShop(set(t, map[string]string{"START_AFTER": "1m"}))
	address := start(t, shop)
	get(t, address+"/healthz").is(t, 503)
	get(t, address+"/browse").is(t, 503)

	shop = newShop(set(t, map[string]string{"START_AFTER": "1m"}))
	shop.started = time.Now().Add(-time.Minute)
	get(t, start(t, shop)+"/healthz").is(t, 200)
}

func TestSlowToAnswer(t *testing.T) {
	address := start(t, newShop(set(t, map[string]string{"ANSWER_AFTER": "300ms"})))
	began := time.Now()
	get(t, address+"/browse").is(t, 200)
	if took := time.Since(began); took < 300*time.Millisecond {
		t.Errorf("the answer took %s", took)
	}
}

func TestAnAnswerCostsCPU(t *testing.T) {
	var before, after syscall.Rusage
	if err := syscall.Getrusage(syscall.RUSAGE_SELF, &before); err != nil {
		t.Fatal(err)
	}
	address := start(t, newShop(set(t, map[string]string{"CPU_PER_ANSWER": "200ms"})))
	get(t, address+"/browse").is(t, 200)
	if err := syscall.Getrusage(syscall.RUSAGE_SELF, &after); err != nil {
		t.Fatal(err)
	}
	// Half, since on another system than Linux the shop counts time, and a
	// busy machine gives it less CPU in that time.
	if used := time.Duration(after.Utime.Nano() - before.Utime.Nano()); used < 100*time.Millisecond {
		t.Errorf("the answer used %s of CPU", used)
	}
}

func TestWrongAnswers(t *testing.T) {
	address := start(t, newShop(set(t, map[string]string{"WRONG_ANSWERS": "status"})))
	get(t, address+"/browse").is(t, 500)
	get(t, address+"/healthz").is(t, 200)
	address = start(t, newShop(set(t, map[string]string{"WRONG_ANSWERS": "body"})))
	if answer := get(t, address+"/browse").is(t, 200); answer.body["version"] != nil {
		t.Errorf("the answer is %s", answer.text)
	}
}

func TestMemoryIsHeldFromTheStart(t *testing.T) {
	shop := newShop(set(t, map[string]string{"HOLD_MIB": "3"}))
	if len(shop.held) != 3<<20 || shop.held[4096] != 1 {
		t.Errorf("it holds %d bytes", len(shop.held))
	}
}

func TestACopyThatHangsAnswersNothingMore(t *testing.T) {
	shop := newShop(set(t, map[string]string{"HANG_PATH": "/fault/hang"}))
	address := start(t, shop)
	get(t, address+"/fault/hang").is(t, 405)
	get(t, address+"/healthz").is(t, 200)
	if answer := ask(t, "POST", address+"/fault/hang", "", "").is(t, 200); answer.body["hangs"] != shop.copy {
		t.Errorf("the answer is %s", answer.text)
	}
	impatient := http.Client{Timeout: 200 * time.Millisecond}
	for _, path := range []string{"/healthz", "/browse"} {
		if response, err := impatient.Get(address + path); err == nil {
			response.Body.Close()
			t.Errorf("%s answered %s", path, response.Status)
		}
	}
}

func TestThePathThatEatsMemoryBeginsOnce(t *testing.T) {
	shop := newShop(set(t, map[string]string{"MEMORY_PATH": "/fault/memory"}))
	began := make(chan struct{}, 2)
	shop.eat = func() { began <- struct{}{} }
	address := start(t, shop)
	for range 2 {
		ask(t, "POST", address+"/fault/memory", "", "").is(t, 200)
	}
	<-began
	select {
	case <-began:
		t.Error("it began twice")
	case <-time.After(50 * time.Millisecond):
	}
}

// Told to end, the shop takes no new caller, and the one it has begun with
// gets a whole answer.
func TestItFinishesWhatItHasBegun(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	address := "http://" + listener.Addr().String()
	stop, ended := make(chan os.Signal, 1), make(chan error, 1)
	inside := make(chan struct{})
	shop := newShop(set(t, map[string]string{"ANSWER_AFTER": "300ms"}))
	go func() {
		ended <- serve(listener, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			close(inside)
			shop.ServeHTTP(w, r)
		}), stop)
	}()
	status := make(chan int, 1)
	go func() {
		response, err := http.Get(address + "/browse")
		if err != nil {
			status <- 0
			return
		}
		_, _ = io.Copy(io.Discard, response.Body)
		response.Body.Close()
		status <- response.StatusCode
	}()
	<-inside
	stop <- syscall.SIGTERM
	if got := <-status; got != 200 {
		t.Errorf("the answer under way ended with %d", got)
	}
	if err := <-ended; err != nil {
		t.Error(err)
	}
	if _, err := net.Dial("tcp", listener.Addr().String()); err == nil {
		t.Error("it still takes connections")
	}
}

// A caller that keeps one connection and sends one POST after another over it,
// which its client never sends twice, loses none while the shop ends: the shop
// tells it to go before it closes the connection. What the caller does next is
// not tested: in a cluster, its address leads to another copy by then.
func TestACallerThatKeepsItsConnectionIsToldToGo(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	stop, ended := make(chan os.Signal, 1), make(chan error, 1)
	go func() { ended <- serve(listener, newShop(set(t, nil)), stop) }()
	connections := 0
	client := http.Client{Transport: &http.Transport{
		DialContext: func(ctx context.Context, network, address string) (net.Conn, error) {
			connections++
			return (&net.Dialer{}).DialContext(ctx, network, address)
		},
	}}
	for answered := 0; ; answered++ {
		if answered == 50 {
			stop <- syscall.SIGTERM
		}
		response, err := client.Post("http://"+listener.Addr().String()+"/pay", "text/plain", strings.NewReader("order"))
		if err != nil {
			t.Fatalf("a request was lost after %d answers: %v", answered, err)
		}
		_, _ = io.Copy(io.Discard, response.Body)
		response.Body.Close()
		if response.Close {
			if answered < 50 {
				t.Errorf("it was told to go after %d answers, before the shop was told to end", answered)
			}
			if connections != 1 {
				t.Errorf("it needed %d connections: the shop closed one without a word", connections)
			}
			break
		}
		time.Sleep(time.Millisecond)
	}
	if err := <-ended; err != nil {
		t.Error(err)
	}
}

func TestAValueItCannotUseIsNamed(t *testing.T) {
	for name, env := range map[string]map[string]string{
		"PORT":           {"PORT": "http"},
		"ROLE":           {"ROLE": "basket"},
		"CHECKOUT":       {"ROLE": "cart"},
		"START_AFTER":    {"START_AFTER": "20"},
		"ANSWER_AFTER":   {"ANSWER_AFTER": "-1s"},
		"CPU_PER_ANSWER": {"CPU_PER_ANSWER": "much"},
		"WRONG_ANSWERS":  {"WRONG_ANSWERS": "yes"},
		"HOLD_MIB":       {"HOLD_MIB": "200Mi"},
		"HANG_PATH":      {"HANG_PATH": "/healthz"},
		"MEMORY_PATH":    {"MEMORY_PATH": "/fault/x", "HANG_PATH": "/fault/x"},
		"ON_SIGTERM":     {"ON_SIGTERM": "wait"},
	} {
		if _, err := read(func(name string) string { return env[name] }); err == nil || !strings.Contains(err.Error(), name+" ") {
			t.Errorf("%s: the error is %v", name, err)
		}
	}
}

func TestTheHealthCheckAsksWhereTheShopListens(t *testing.T) {
	shop := newShop(set(t, map[string]string{"HANG_PATH": "/fault/hang"}))
	address, err := url.Parse(start(t, shop))
	if err != nil {
		t.Fatal(err)
	}
	if err := healthcheck("http://localhost:"+address.Port()+"/healthz", ""); err != nil {
		t.Error(err)
	}
	if err := healthcheck("http://localhost:8080/healthz", address.Port()); err != nil {
		t.Error(err)
	}
	if err := healthcheck("http://localhost/nothing-here", address.Port()); err == nil {
		t.Error("a path that is not there is healthy")
	}
}
