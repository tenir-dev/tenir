// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"fmt"
	"net"
	"os"
	"strings"
	"sync"

	"golang.org/x/net/dns/dnsmessage"
)

// clusterDomain is the end of every name that a cluster's DNS answers for.
const clusterDomain = ".cluster.local."

// names stands in for the cluster's DNS. It answers with the addresses of a
// name it knows, with no record for its other types, and that there is no such
// name for the rest: that is what a cluster answers for a Service without
// selected pods that are ready. Envoy lets go of a version's pods at that
// answer, and keeps the ones it has when a lookup fails.
type names struct {
	mu    sync.Mutex
	known map[string][][4]byte
}

// set replaces what the server knows: addresses by a Service's name,
// `<service>.<namespace>.svc`.
func (n *names) set(services map[string][]string) {
	known := map[string][][4]byte{}
	for service, addresses := range services {
		name := service + clusterDomain
		known[name] = nil
		for _, address := range addresses {
			known[name] = append(known[name], [4]byte(net.ParseIP(address).To4()))
		}
	}
	n.mu.Lock()
	defer n.mu.Unlock()
	n.known = known
}

func (n *names) answer(query []byte) ([]byte, error) {
	var m dnsmessage.Message
	if err := m.Unpack(query); err != nil {
		return nil, err
	}
	if len(m.Questions) != 1 {
		return nil, fmt.Errorf("%d questions", len(m.Questions))
	}
	q := m.Questions[0]
	n.mu.Lock()
	addresses, known := n.known[strings.ToLower(q.Name.String())]
	n.mu.Unlock()
	m.Response, m.Authoritative, m.RecursionAvailable = true, true, true
	m.Answers, m.Authorities, m.Additionals = nil, nil, nil
	if !known {
		m.RCode = dnsmessage.RCodeNameError
	}
	if q.Type == dnsmessage.TypeA {
		for _, address := range addresses {
			m.Answers = append(m.Answers, dnsmessage.Resource{
				Header: dnsmessage.ResourceHeader{Name: q.Name, Type: q.Type, Class: q.Class, TTL: 5},
				Body:   &dnsmessage.AResource{A: address},
			})
		}
	}
	return m.Pack()
}

// serve answers on a port of its own, and writes the resolv.conf that sends a
// container there, with the search path of a pod in the door's namespace.
func (n *names) serve(resolvConf string) error {
	conn, err := net.ListenPacket("udp", "127.0.0.1:0")
	if err != nil {
		return err
	}
	go func() {
		query := make([]byte, 1500)
		for {
			size, from, err := conn.ReadFrom(query)
			if err != nil {
				return
			}
			if answer, err := n.answer(query[:size]); err == nil {
				_, _ = conn.WriteTo(answer, from)
			}
		}
	}()
	return os.WriteFile(resolvConf, fmt.Appendf(nil, "nameserver %s\nsearch tenir-models.svc.cluster.local svc.cluster.local cluster.local\noptions ndots:5\n", conn.LocalAddr()), 0o644)
}
