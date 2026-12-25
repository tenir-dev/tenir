// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"

	"gopkg.in/yaml.v3"
)

// The door as the pack's snapshot holds it: the files of its two
// ConfigMaps, as the pod mounts them, and the command of its container.
type rendered struct {
	config, routes map[string]string
	command        []string
	image          string
}

func readSnapshot(path string) (*rendered, error) {
	text, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	out := &rendered{}
	for _, part := range strings.Split(string(text), "\n=== ")[1:] {
		name, content, _ := strings.Cut(part, "\n")
		decoder := yaml.NewDecoder(strings.NewReader(content))
		for {
			var object struct {
				Kind     string
				Metadata struct{ Name string }
				Data     map[string]string
				Spec     struct {
					Template struct {
						Spec struct {
							Containers []struct {
								Image   string
								Command []string
							}
						}
					}
				}
			}
			err := decoder.Decode(&object)
			if errors.Is(err, io.EOF) {
				break
			}
			if err != nil {
				return nil, fmt.Errorf("%s: %w", name, err)
			}
			switch object.Kind + "/" + object.Metadata.Name {
			case "ConfigMap/door-config":
				out.config = object.Data
			case "ConfigMap/door-routes":
				out.routes = object.Data
			case "Deployment/door":
				out.image = object.Spec.Template.Spec.Containers[0].Image
				out.command = object.Spec.Template.Spec.Containers[0].Command
			}
		}
	}
	if out.config == nil || out.routes == nil || out.command == nil {
		return nil, fmt.Errorf("%s holds no door", path)
	}
	return out, nil
}

type object = map[string]any

// Files is one version of what the pod mounts, which a case may change
// before Envoy reads it.
type files struct {
	bootstrap, clusters, routes object
	version                     string
}

func (r *rendered) parse() (*files, error) {
	f := &files{version: strings.TrimSpace(r.routes["routes-version"])}
	for text, into := range map[string]*object{
		r.config["bootstrap.yaml"]: &f.bootstrap,
		r.routes["clusters.yaml"]:  &f.clusters,
		r.routes["routes.yaml"]:    &f.routes,
	} {
		if err := yaml.Unmarshal([]byte(text), into); err != nil {
			return nil, err
		}
	}
	return f, nil
}

// at walks a value by keys and indexes. A missing step is an error of the
// test itself, so it panics.
func at(value any, path ...any) any {
	for _, step := range path {
		switch step := step.(type) {
		case string:
			found, ok := value.(object)[step]
			if !ok {
				panic(fmt.Sprintf("no %q on the way of %v", step, path))
			}
			value = found
		case int:
			value = value.([]any)[step]
		}
	}
	return value
}

func remove(value any, path ...any) {
	at(value, path...)
	parent := at(value, path[:len(path)-1]...).(object)
	delete(parent, path[len(path)-1].(string))
}

func walk(value any, visit func(object)) {
	switch value := value.(type) {
	case object:
		visit(value)
		for _, inner := range value {
			walk(inner, visit)
		}
	case []any:
		for _, inner := range value {
			walk(inner, visit)
		}
	}
}

// manager is the connection manager of the door's own listener.
func (f *files) manager() object {
	return at(f.bootstrap, "static_resources", "listeners", 0, "filter_chains", 0, "filters", 0, "typed_config").(object)
}

// asker is the filter by which the door asks a version's router.
func (f *files) asker() object {
	for _, filter := range at(f.manager(), "http_filters").([]any) {
		if filter.(object)["name"] == "ask_router" {
			return filter.(object)
		}
	}
	panic("no filter asks the router")
}

// question is what that filter asks, once a request came through to it.
func (f *files) question() object {
	return at(f.asker(), "typed_config", "xds_matcher", "matcher_tree", "prefix_match_map", "map", "/", "action",
		"typed_config", "typed_config", "typed_config").(object)
}

func (f *files) each(suffix string, change func(object)) {
	for _, cluster := range at(f.clusters, "resources").([]any) {
		if strings.HasSuffix(cluster.(object)["name"].(string), suffix) {
			change(cluster.(object))
		}
	}
}

func (f *files) eachRoute(change func(route object)) {
	for _, route := range at(f.routes, "resources", 0, "virtual_hosts", 0, "routes").([]any) {
		if action, ok := route.(object)["route"].(object); ok {
			if _, ok := action["weighted_clusters"]; ok {
				change(action)
			}
		}
	}
}

// remark gives the routes and clusters another version.
func (f *files) remark(version string) {
	for _, file := range []*object{&f.clusters, &f.routes} {
		text, _ := json.Marshal(*file)
		*file = nil
		if err := json.Unmarshal(bytes.ReplaceAll(text, []byte(f.version), []byte(version)), file); err != nil {
			panic(err)
		}
	}
	f.version = version
}

// An envoy is one run of Envoy on one version of the files after another.
type envoy struct {
	w        *world
	dir      string
	turn     int
	cmd      *exec.Cmd
	done     chan struct{}
	log      *lockedBuffer // what Envoy says of itself
	requests *lockedBuffer // a line for each request
	names    []string
	more     []string // directories the pod mounts beside those of every door
}

type lockedBuffer struct {
	mu sync.Mutex
	b  bytes.Buffer
}

func (l *lockedBuffer) Write(p []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.b.Write(p)
}

func (l *lockedBuffer) String() string {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.b.String()
}

// place writes a ConfigMap's files as the kubelet does: a directory of
// their own, and one link that moves from the old to the new.
func place(dir string, turn int, data map[string][]byte) error {
	version := fmt.Sprintf("..v%d", turn)
	if err := os.MkdirAll(filepath.Join(dir, version), 0o755); err != nil {
		return err
	}
	for name, text := range data {
		if err := os.WriteFile(filepath.Join(dir, version, name), text, 0o644); err != nil {
			return err
		}
		link := filepath.Join(dir, name)
		if _, err := os.Lstat(link); err != nil {
			if err := os.Symlink("..data/"+name, link); err != nil {
				return err
			}
		}
	}
	next := filepath.Join(dir, "..data_tmp")
	if err := os.Symlink(version, next); err != nil {
		return err
	}
	return os.Rename(next, filepath.Join(dir, "..data"))
}

func (e *envoy) placeRoutes(f *files) error {
	e.turn++
	data := map[string][]byte{"routes-version": []byte(f.version + "\n")}
	// As rendered, byte for byte, unless the case or this machine changed it.
	if f.version == strings.TrimSpace(e.w.door.routes["routes-version"]) && f.untouched(e.w) {
		for name, text := range e.w.door.routes {
			data[name] = []byte(text)
		}
	} else {
		data["clusters.yaml"], _ = json.Marshal(f.clusters)
		data["routes.yaml"], _ = json.Marshal(f.routes)
	}
	return place(filepath.Join(e.dir, "etc/door-routes"), e.turn, data)
}

func (f *files) untouched(w *world) bool {
	fresh, err := w.door.parse()
	if err != nil {
		return false
	}
	one, _ := json.Marshal([]object{fresh.bootstrap, fresh.clusters, fresh.routes})
	two, _ := json.Marshal([]object{f.bootstrap, f.clusters, f.routes})
	return bytes.Equal(one, two)
}

// start runs Envoy on the files, as the pod's container does.
func (w *world) start(name string, f *files) (*envoy, error) {
	e := &envoy{w: w, dir: filepath.Join(w.dir, name), done: make(chan struct{}), log: &lockedBuffer{}, requests: &lockedBuffer{}}
	for _, dir := range []string{"etc/door", "etc/door-routes", "run/door/serving", "run/door/admin"} {
		if err := os.MkdirAll(filepath.Join(e.dir, dir), 0o755); err != nil {
			return nil, err
		}
	}
	if err := os.Chmod(filepath.Join(e.dir, "run/door/admin"), 0o777); err != nil {
		return nil, err
	}
	config := map[string][]byte{"serving.yaml": []byte(w.door.config["serving.yaml"])}
	if f.untouched(w) {
		config["bootstrap.yaml"] = []byte(w.door.config["bootstrap.yaml"])
	} else {
		config["bootstrap.yaml"], _ = json.Marshal(f.bootstrap)
	}
	// What only the door that tasks and agents call has.
	var workloads error
	if text, ok := w.door.config["workloads.yaml"]; ok {
		config["workloads.yaml"] = []byte(text)
		for _, dir := range []string{"run/door/workloads", "run/door/servicedns-ca"} {
			workloads = errors.Join(workloads, os.MkdirAll(filepath.Join(e.dir, dir), 0o755))
			e.more = append(e.more, dir)
		}
		workloads = errors.Join(workloads,
			place(filepath.Join(e.dir, "run/door/workloads"), 1, map[string][]byte{"credential-bundle.pem": w.pki.workloads}),
			place(filepath.Join(e.dir, "run/door/servicedns-ca"), 1, map[string][]byte{"trust-bundle.pem": w.pki.servicesCert}))
	}
	if w.native != "" {
		for name, text := range config {
			config[name] = w.localPaths(e.dir, text)
		}
	}
	if err := errors.Join(
		workloads,
		place(filepath.Join(e.dir, "etc/door"), 1, config),
		place(filepath.Join(e.dir, "run/door/serving"), 1, map[string][]byte{"tls.crt": w.pki.servingCert, "tls.key": w.pki.servingKey}),
		e.placeRoutes(f),
	); err != nil {
		return nil, err
	}
	validate := e.command("validate", append(w.door.command[1:len(w.door.command):len(w.door.command)], "--mode", "validate"))
	if text, err := validate.CombinedOutput(); err != nil {
		return nil, fmt.Errorf("envoy --mode validate: %w\n%s", err, text)
	}
	e.cmd = e.command("serve", w.door.command[1:])
	e.cmd.Stdout, e.cmd.Stderr = e.requests, e.log
	if err := e.cmd.Start(); err != nil {
		return nil, err
	}
	go func() {
		_ = e.cmd.Wait()
		close(e.done)
	}()
	for range 300 {
		if code, _ := w.status("/loaded"); code == http.StatusOK {
			return e, nil
		}
		select {
		case <-e.done:
			return nil, fmt.Errorf("Envoy ended: %s", e.log)
		case <-time.After(100 * time.Millisecond):
		}
	}
	e.stop()
	return nil, fmt.Errorf("Envoy did not come up: %s", e.log)
}

func (e *envoy) command(what string, args []string) *exec.Cmd {
	if e.w.native != "" {
		args = append([]string{}, args...)
		for i, arg := range args {
			args[i] = strings.Replace(arg, "/etc/door", filepath.Join(e.dir, "etc/door"), 1)
		}
		cmd := exec.Command(e.w.native, args...)
		cmd.Dir = e.dir
		return cmd
	}
	mount := func(at string) string { return filepath.Join(e.dir, at) + ":/" + at }
	var more []string
	for _, dir := range e.more {
		more = append(more, "-v", mount(dir))
	}
	return exec.Command("docker", append(append([]string{
		"run", "--rm", "--name", "models-door-" + what, "--network", "host", "--user", "65532", "--memory", "1g",
		"-v", e.w.resolvConf + ":/etc/resolv.conf:ro",
		"-v", mount("etc/door"), "-v", mount("etc/door-routes"), "-v", mount("run/door/serving"), "-v", mount("run/door/admin"),
	}, append(more, "--entrypoint", e.w.door.command[0], e.w.door.image)...), args...)...)
}

func (e *envoy) stop() {
	if e.w.native == "" {
		_ = exec.Command("docker", "rm", "-f", "models-door-serve").Run()
	} else {
		_ = e.cmd.Process.Signal(syscall.SIGTERM)
	}
	<-e.done
	_ = os.WriteFile(filepath.Join(e.w.out, filepath.Base(e.dir)+".log"), []byte(e.log.String()+e.requests.String()), 0o644)
}
