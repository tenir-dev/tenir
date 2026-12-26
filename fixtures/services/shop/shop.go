// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"context"
	"crypto/tls"
	"encoding/json"
	"io"
	"log"
	"mime"
	"net"
	"net/http"
	"os"
	"sync"
	"sync/atomic"
	"time"
)

// The headers of every answer, so that a caller can count who answered.
const (
	versionHeader = "Shop-Version"
	copyHeader    = "Shop-Copy"
)

// maxBody is the most of an order, or of the checkout's answer, that is read.
const maxBody = 1 << 20

type shop struct {
	settings
	copy    string // this copy's name, which in Kubernetes is its pod's
	started time.Time
	client  *http.Client // a cart's, for the checkout
	dialer  *tls.Dialer  // a checkout's, for the bank

	hangs atomic.Bool
	eat   func() // takes memory until the process is killed, or a test's stand-in
	eats  sync.Once
	held  []byte
}

func newShop(set settings) *shop {
	name, err := os.Hostname()
	if err != nil {
		name = "unknown"
	}
	// A connection for each order: the cart then finds whoever answers for
	// the checkout now, and an order that is lost is seen, since Go sends one
	// again by itself only over a connection that it kept.
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.DisableKeepAlives = true
	return &shop{
		settings: set,
		copy:     name,
		started:  time.Now(),
		client:   &http.Client{Timeout: 30 * time.Second, Transport: transport},
		dialer:   &tls.Dialer{},
		eat:      eatMemory,
		held:     touched(set.holdMiB),
	}
}

func (s *shop) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set(versionHeader, s.version)
	w.Header().Set(copyHeader, s.copy)
	if s.hangs.Load() {
		// Until the caller gives up, which the server only notices once the
		// body is read. Then no answer at all, not an empty one.
		_, _ = io.Copy(io.Discard, r.Body)
		<-r.Context().Done()
		panic(http.ErrAbortHandler)
	}
	if time.Since(s.started) < s.startAfter {
		refuse(w, http.StatusServiceUnavailable, "the shop is starting: ask again in a moment")
		return
	}
	switch path := r.URL.Path; {
	case path == "/healthz":
		only(w, r, http.MethodGet, func() { _, _ = io.WriteString(w, "ok\n") })
	case path == s.hangPath && path != "":
		only(w, r, http.MethodPost, func() {
			s.hangs.Store(true)
			log.Print("asked to hang: this copy answers nothing more until it is started again")
			answer(w, http.StatusOK, map[string]any{"hangs": s.copy})
		})
	case path == s.memoryPath && path != "":
		only(w, r, http.MethodPost, func() {
			log.Print("asked to eat memory: this copy goes on until it is killed")
			answer(w, http.StatusOK, map[string]any{"eats": s.copy})
			s.eats.Do(func() { go s.eat() })
		})
	case path == "/browse" && s.role == checkout:
		only(w, r, http.MethodGet, func() { s.work(w, r, s.browse) })
	case path == "/pay" && s.role == checkout:
		only(w, r, http.MethodPost, func() { s.work(w, r, s.pay) })
	case path == "/order" && s.role == cart:
		only(w, r, http.MethodGet, func() { s.work(w, r, s.order) })
	default:
		refuse(w, http.StatusNotFound, "the "+s.role+" has nothing at this path")
	}
}

// work gives an answer with the faults that every answer of the shop has.
func (s *shop) work(w http.ResponseWriter, r *http.Request, give http.HandlerFunc) {
	time.Sleep(s.answerAfter)
	burn(s.cpuPerAnswer)
	switch s.wrongAnswers {
	case wrongStatus:
		refuse(w, http.StatusInternalServerError, "WRONG_ANSWERS asks for this")
	case wrongBody:
		answer(w, http.StatusOK, map[string]any{"sorry": "WRONG_ANSWERS asks for this"})
	default:
		give(w, r)
	}
}

func (s *shop) browse(w http.ResponseWriter, _ *http.Request) {
	answer(w, http.StatusOK, map[string]any{
		"goods":   []string{"cup", "pen", "bag"},
		"version": s.version,
		"copy":    s.copy,
	})
}

// pay takes an order and "pays" it: it opens one TLS connection to the
// bank, checks its certificate, and closes it. So the host and the
// key have to be there, as for real, and nothing is sent.
func (s *shop) pay(w http.ResponseWriter, r *http.Request) {
	kind, _, err := mime.ParseMediaType(r.Header.Get("Content-Type"))
	if err != nil || kind != "application/json" {
		refuse(w, http.StatusUnsupportedMediaType, "send the order as application/json")
		return
	}
	var asked struct {
		Order string `json:"order"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxBody)).Decode(&asked); err != nil || asked.Order == "" {
		refuse(w, http.StatusBadRequest, `send an order, such as {"order": "test-0001"}`)
		return
	}
	if s.payKey == "" || s.payHost == "" {
		refuse(w, http.StatusServiceUnavailable, "the shop cannot be paid: set PAY_HOST and PAY_KEY")
		return
	}
	if err := s.reachBank(r.Context()); err != nil {
		log.Printf("the bank: %v", err)
		refuse(w, http.StatusBadGateway, "the shop does not reach "+s.payHost+" over TLS: its log says why")
		return
	}
	answer(w, http.StatusOK, map[string]any{
		"paid":    true,
		"order":   asked.Order,
		"version": s.version,
		"copy":    s.copy,
	})
}

func (s *shop) reachBank(ctx context.Context) error {
	address := s.payHost
	if _, _, err := net.SplitHostPort(address); err != nil {
		address = net.JoinHostPort(address, "443")
	}
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	connection, err := s.dialer.DialContext(ctx, "tcp", address)
	if err != nil {
		return err
	}
	return connection.Close()
}

// order asks the checkout and passes its answer on: the status and the body,
// which names the checkout's version and copy. The headers name the cart's.
func (s *shop) order(w http.ResponseWriter, r *http.Request) {
	request, err := http.NewRequestWithContext(r.Context(), http.MethodGet, s.checkout.JoinPath("browse").String(), nil)
	if err != nil {
		refuse(w, http.StatusInternalServerError, err.Error())
		return
	}
	response, err := s.client.Do(request)
	if err != nil {
		log.Printf("the checkout: %v", err)
		refuse(w, http.StatusBadGateway, "the checkout does not answer the cart: the cart's log says why")
		return
	}
	defer response.Body.Close()
	body, err := io.ReadAll(io.LimitReader(response.Body, maxBody))
	if err != nil {
		log.Printf("the checkout: %v", err)
		refuse(w, http.StatusBadGateway, "the checkout's answer broke off: the cart's log says why")
		return
	}
	w.Header().Set("Content-Type", response.Header.Get("Content-Type"))
	w.WriteHeader(response.StatusCode)
	_, _ = w.Write(body)
}

func only(w http.ResponseWriter, r *http.Request, method string, do func()) {
	if r.Method != method {
		w.Header().Set("Allow", method)
		refuse(w, http.StatusMethodNotAllowed, "ask this path with "+method)
		return
	}
	do()
}

func refuse(w http.ResponseWriter, status int, why string) {
	answer(w, status, map[string]any{"error": why})
}

func answer(w http.ResponseWriter, status int, body map[string]any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
