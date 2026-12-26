// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

type tried struct {
	Ready     bool   `json:"ready"`
	ReadyMs   int64  `json:"readyMs,omitempty"`
	Last      string `json:"last,omitempty"`
	Status    int    `json:"status,omitempty"`
	AnswerMs  int64  `json:"answerMs,omitempty"`
	Processes int    `json:"processes"`
	Resident  int64  `json:"residentBytes"`
	Peak      int64  `json:"peakBytes"`
	IdleMilli int64  `json:"idleMilliCpu"`
	Unread    int    `json:"unread,omitempty"`
}

// drive tries the image that runs beside it in one pod: it waits for the
// ready path on localhost, sends one request, and reads from /proc what the
// image's processes use. The result goes into the termination message, the
// one way out of a pod that no network reaches.
func drive(args []string) {
	flags := flag.NewFlagSet("drive", flag.ExitOnError)
	port := flags.Int("port", 8080, "the port of the image")
	ready := flags.String("ready", "/healthz", "the ready path")
	path := flags.String("path", "/pay", "the path of the one request")
	within := flags.Duration("within", 60*time.Second, "how long it may take to be ready")
	idle := flags.Duration("idle", 10*time.Second, "how long the idle use is measured")
	_ = flags.Parse(args)

	base := fmt.Sprintf("http://127.0.0.1:%d", *port)
	client := &http.Client{Timeout: 2 * time.Second}
	var result tried
	began := time.Now()
	for time.Since(began) < *within {
		response, err := client.Get(base + *ready)
		if err == nil {
			_, _ = io.Copy(io.Discard, response.Body)
			response.Body.Close()
			result.Last = response.Status
			if response.StatusCode == http.StatusOK {
				result.Ready, result.ReadyMs = true, time.Since(began).Milliseconds()
				break
			}
		} else {
			result.Last = err.Error()
		}
		time.Sleep(100 * time.Millisecond)
	}
	if result.Ready {
		sent := time.Now()
		if response, err := client.Get(base + *path); err == nil {
			_, _ = io.Copy(io.Discard, response.Body)
			response.Body.Close()
			result.Status, result.AnswerMs = response.StatusCode, time.Since(sent).Milliseconds()
		}
	}
	before := beside()
	time.Sleep(*idle)
	after := beside()
	result.Processes, result.Resident, result.Peak, result.Unread = after.count, after.resident, after.peak, after.unread
	result.IdleMilli = (after.ticks - before.ticks) * 10 * 1000 / idle.Milliseconds()
	text, _ := json.Marshal(result)
	log.Println(string(text))
	if err := os.WriteFile(env("RESULT", "/dev/termination-log"), text, 0o644); err != nil {
		log.Fatal(err)
	}
}

type use struct {
	count, unread         int
	resident, peak, ticks int64
}

// beside adds up what /proc says of every process of the pod but its own
// and the pod's pause process. Any user may read these two files.
func beside() use {
	var all use
	paths, _ := filepath.Glob("/proc/[0-9]*")
	for _, dir := range paths {
		pid, _ := strconv.Atoi(filepath.Base(dir))
		status, err := os.ReadFile(dir + "/status")
		if err != nil {
			all.unread++
			continue
		}
		fields := map[string]string{}
		for _, line := range strings.Split(string(status), "\n") {
			if name, value, found := strings.Cut(line, ":"); found {
				fields[name] = strings.TrimSpace(value)
			}
		}
		if pid == os.Getpid() || fields["Name"] == "pause" {
			continue
		}
		stat, err := os.ReadFile(dir + "/stat")
		if err != nil {
			all.unread++
			continue
		}
		after := strings.Fields(string(stat[strings.LastIndexByte(string(stat), ')')+1:]))
		user, _ := strconv.ParseInt(after[11], 10, 64)
		system, _ := strconv.ParseInt(after[12], 10, 64)
		all.count++
		all.ticks += user + system
		all.resident += kib(fields["VmRSS"])
		all.peak += kib(fields["VmHWM"])
		log.Printf("beside: pid %d %s, uid %s, rss %s, peak %s", pid, fields["Name"], fields["Uid"], fields["VmRSS"], fields["VmHWM"])
	}
	return all
}

func kib(text string) int64 {
	n, _ := strconv.ParseInt(strings.TrimSuffix(text, " kB"), 10, 64)
	return n << 10
}
