// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// Renders Agent Substrate's manifests as Tenir's installer image holds them,
// base.patch applied, with and without what tenir-manifests puts in. The
// image build copies this file into the release's
// cmd/ate-setup/internal/kustomize and runs it, so an image whose manifests
// render otherwise is never pushed. TENIR_MANIFESTS names the script.
package kustomize

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"go.ate.dev/substrate/cmd/ate-setup/internal/config"
	"sigs.k8s.io/yaml"
)

type object = map[string]any

// manifests copies the release's manifests/ate-install into a temporary
// directory, where tenir-manifests may change them.
func manifests(t *testing.T) string {
	t.Helper()
	dir := filepath.Join(t.TempDir(), "manifests")
	if err := os.CopyFS(dir, os.DirFS(filepath.Join("..", "..", "..", "..", "manifests"))); err != nil {
		t.Fatal(err)
	}
	return filepath.Join(dir, "ate-install")
}

// tenirManifests runs the script with these settings files.
func tenirManifests(t *testing.T, dir string, settings map[string]string) {
	t.Helper()
	script := os.Getenv("TENIR_MANIFESTS")
	if script == "" {
		t.Fatal("TENIR_MANIFESTS names no script")
	}
	folder := t.TempDir()
	for name, text := range settings {
		if err := os.WriteFile(filepath.Join(folder, name), []byte(text), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	out, err := exec.Command("sh", script, folder, dir).CombinedOutput()
	if err != nil {
		t.Fatalf("tenir-manifests: %v: %s", err, out)
	}
}

func documents(t *testing.T, raw []byte) []object {
	t.Helper()
	var objects []object
	for _, doc := range bytes.Split(raw, []byte("\n---")) {
		var o object
		if err := yaml.Unmarshal(doc, &o); err != nil {
			t.Fatal(err)
		}
		if o != nil {
			objects = append(objects, o)
		}
	}
	return objects
}

func render(t *testing.T, dir, overlay string) []object {
	t.Helper()
	raw, err := Build(filepath.Join(dir, overlay))
	if err != nil {
		t.Fatal(err)
	}
	return documents(t, raw)
}

func get(o any, path ...string) any {
	for _, key := range path {
		m, ok := o.(object)
		if !ok {
			return nil
		}
		o = m[key]
	}
	return o
}

func find(t *testing.T, objects []object, kind, name string) object {
	t.Helper()
	for _, o := range objects {
		if o["kind"] == kind && get(o, "metadata", "name") == name {
			return o
		}
	}
	t.Fatalf("no %s %s", kind, name)
	return nil
}

func container(t *testing.T, workload object, list, name string) object {
	t.Helper()
	items, _ := get(workload, "spec", "template", "spec", list).([]any)
	for _, c := range items {
		if get(c, "name") == name {
			return c.(object)
		}
	}
	t.Fatalf("no %s %s", list, name)
	return nil
}

func names(items any, key string) []string {
	var out []string
	list, _ := items.([]any)
	for _, item := range list {
		if v, ok := get(item, key).(string); ok {
			out = append(out, v)
		}
	}
	return out
}

func refs(c object) []string {
	var out []string
	list, _ := c["envFrom"].([]any)
	for _, item := range list {
		for _, kind := range []string{"configMapRef", "secretRef"} {
			if n, ok := get(item, kind, "name").(string); ok {
				out = append(out, kind+"/"+n)
			}
		}
	}
	return out
}

func contains(list []string, want string) bool {
	for _, item := range list {
		if item == want {
			return true
		}
	}
	return false
}

func argsOf(c object) []string {
	var out []string
	list, _ := c["args"].([]any)
	for _, a := range list {
		out = append(out, a.(string))
	}
	return out
}

func sidecars(t *testing.T, objects []object) []object {
	return []object{
		container(t, find(t, objects, "DaemonSet", "atelet"), "initContainers", "objectstore-plugin"),
		container(t, find(t, objects, "Deployment", "ate-api-server"), "initContainers", "objectstore-plugin"),
	}
}

func TestTenirBaseReadsTheSnapshotStore(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, nil)
	objects := render(t, dir, "base")
	for _, c := range sidecars(t, objects) {
		if contains(names(c["env"], "name"), "ATE_STORAGE_BACKEND") {
			t.Errorf("a literal ATE_STORAGE_BACKEND is left on a sidecar: %v", c["env"])
		}
		for _, want := range []string{"configMapRef/ate-snapshot-store", "secretRef/ate-snapshot-store-keys"} {
			if !contains(refs(c), want) {
				t.Errorf("a sidecar does not read %s: %v", want, refs(c))
			}
		}
	}
	atelet := find(t, objects, "DaemonSet", "atelet")
	for _, a := range argsOf(container(t, atelet, "containers", "atelet")) {
		if strings.HasPrefix(a, "--image-credential-provider") {
			t.Errorf("atelet keeps %s with no setting", a)
		}
	}
	for _, v := range names(get(atelet, "spec", "template", "spec", "volumes"), "name") {
		if strings.HasPrefix(v, "image-credential-provider") {
			t.Errorf("atelet keeps the volume %s with no setting", v)
		}
	}
	for _, o := range objects {
		if get(o, "metadata", "name") == "ate-snapshot-store" {
			t.Error("the base holds an ate-snapshot-store with no setting")
		}
	}
}

// secretRefs are the Secrets a sidecar reads its environment from, each
// with whether it may be missing.
func secretRefs(c object) map[string]bool {
	out := map[string]bool{}
	list, _ := c["envFrom"].([]any)
	for _, item := range list {
		if n, ok := get(item, "secretRef", "name").(string); ok {
			optional, _ := get(item, "secretRef", "optional").(bool)
			out[n] = optional
		}
	}
	return out
}

// A charter of Tenir 0.8.0 gives no Secret: the sidecars read
// ate-snapshot-store-keys when it is there.
func TestTenirSnapshotSecretOf080IsOptional(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, nil)
	for _, c := range sidecars(t, render(t, dir, "base")) {
		secrets := secretRefs(c)
		if optional, ok := secrets["ate-snapshot-store-keys"]; !ok || !optional || len(secrets) != 1 {
			t.Errorf("a sidecar does not read ate-snapshot-store-keys alone, as optional: %v", secrets)
		}
	}
}

// The Secret the charter names is the one both sidecars read, and they do
// not start without it.
func TestTenirSnapshotSecretIsTheChartersOwn(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, map[string]string{"snapshot-store-secret": "acme-snapshot-keys"})
	for _, c := range sidecars(t, render(t, dir, "base")) {
		secrets := secretRefs(c)
		if optional, ok := secrets["acme-snapshot-keys"]; !ok || optional || len(secrets) != 1 {
			t.Errorf("a sidecar does not read acme-snapshot-keys alone, as needed: %v", secrets)
		}
		if !contains(refs(c), "configMapRef/ate-snapshot-store") {
			t.Errorf("a sidecar no longer reads the ConfigMap: %v", refs(c))
		}
	}
}

// A charter that names no Secret: the sidecars read none, so that a store
// reached with the pods' own identity takes no key from an earlier one.
func TestTenirNoSnapshotSecret(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, map[string]string{"snapshot-store-secret": ""})
	for _, c := range sidecars(t, render(t, dir, "base")) {
		if secrets := secretRefs(c); len(secrets) != 0 {
			t.Errorf("a sidecar reads a Secret no charter names: %v", secrets)
		}
	}
}

func TestTenirSnapshotSecretMustBeAName(t *testing.T) {
	for _, name := range []string{"Acme", "a b", "acme\n        - configMapRef:", "../acme", "-acme", "acme_keys"} {
		dir := manifests(t)
		folder := t.TempDir()
		if err := os.WriteFile(filepath.Join(folder, "snapshot-store-secret"), []byte(name), 0o644); err != nil {
			t.Fatal(err)
		}
		if out, err := exec.Command("sh", os.Getenv("TENIR_MANIFESTS"), folder, dir).CombinedOutput(); err == nil {
			t.Errorf("the name %q was taken: %s", name, out)
		}
	}
}

// An install on GCS names gcp.projectID, which the transfer account's email
// is built in. In a pod, as Tenir's installer runs, ate-setup reaches the
// cluster through the pod's account and asks gcloud for nothing.
func TestTenirInstallerInAPodAsksNoCredentials(t *testing.T) {
	c := &config.Config{ProjectID: "acme"}
	t.Setenv("KUBERNETES_SERVICE_HOST", "")
	if err := c.EnsureClusterCredentials(context.Background()); err == nil {
		t.Fatal("outside a pod, a project with no cluster named was taken")
	}
	t.Setenv("KUBERNETES_SERVICE_HOST", "10.96.0.1")
	if err := c.EnsureClusterCredentials(context.Background()); err != nil {
		t.Errorf("in a pod, gcp.projectID made ate-setup ask for credentials: %v", err)
	}
}

// The base holds no object of GKE's managed Prometheus, whose kinds other
// clusters do not define: ate-setup's apply of one fails the whole install.
func TestTenirBaseAppliesOnAnyCluster(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, nil)
	for _, o := range render(t, dir, "base") {
		if version, _ := o["apiVersion"].(string); strings.HasPrefix(version, "monitoring.googleapis.com/") {
			t.Errorf("the base holds %v %v, which only GKE defines", o["kind"], get(o, "metadata", "name"))
		}
	}
}

// The egress gateway's Envoy validates what it calls against the roots in
// /etc/ssl/certs/ca-certificates.crt. ate-setup renders atenet-egress.yaml on
// its own, outside the base, so the test reads the file. An init container of
// the same image writes the public roots and the servicedns trust bundle into
// a volume, and the Envoy container mounts that file over its own.
func TestTenirEgressTrustsServicednsCA(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, nil)
	raw, err := os.ReadFile(filepath.Join(dir, "atenet-egress.yaml"))
	if err != nil {
		t.Fatal(err)
	}
	egress := find(t, documents(t, raw), "Deployment", "atenet-egress")
	envoy := container(t, egress, "containers", "envoy")
	merge := container(t, egress, "initContainers", "merge-upstream-ca")
	if merge["image"] != envoy["image"] || merge["image"] != "${ENVOY_DATAPLANE_IMAGE}" {
		t.Errorf("the init container's image is not the Envoy container's placeholder: %v, %v", merge["image"], envoy["image"])
	}
	var words []string
	for _, w := range merge["command"].([]any) {
		words = append(words, w.(string))
	}
	command := strings.Join(words, " ")
	for _, want := range []string{
		"/etc/ssl/certs/ca-certificates.crt",
		"/run/servicedns.podcert.ate.dev/trust-bundle.pem",
		"/merged/ca-certificates.crt",
	} {
		if !strings.Contains(command, want) {
			t.Errorf("the init container's command does not name %s: %s", want, command)
		}
	}
	mounts := map[string]string{}
	for _, m := range merge["volumeMounts"].([]any) {
		mounts[get(m, "name").(string)] = get(m, "mountPath").(string)
	}
	if mounts["upstream-ca"] != "/merged" || mounts["servicedns"] != "/run/servicedns.podcert.ate.dev" {
		t.Errorf("the init container's mounts are %v", mounts)
	}
	var over object
	for _, m := range envoy["volumeMounts"].([]any) {
		if get(m, "name") == "upstream-ca" {
			over = m.(object)
		}
	}
	if over == nil || over["mountPath"] != "/etc/ssl/certs/ca-certificates.crt" || over["subPath"] != "ca-certificates.crt" || over["readOnly"] != true {
		t.Errorf("Envoy does not mount the merged roots over its own: %v", over)
	}
	for _, v := range get(egress, "spec", "template", "spec", "volumes").([]any) {
		if get(v, "name") == "upstream-ca" {
			if _, ok := get(v, "emptyDir").(object); !ok {
				t.Errorf("the merged roots' volume is not an emptyDir: %v", v)
			}
			return
		}
	}
	t.Error("the egress Deployment has no volume upstream-ca")
}

func TestTenirBaseWithSettings(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, map[string]string{
		"snapshot-store.yaml": "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: ate-snapshot-store\n  namespace: ate-system\ndata:\n  ATE_STORAGE_BACKEND: s3\n  AWS_ENDPOINT_URL: https://objects.example.com\n",
		"image-credential-provider-config": "/etc/kubelet/credential-providers.yaml",
		"image-credential-provider-bin-dir": "/usr/libexec/kubelet-plugins",
	})
	objects := render(t, dir, "base")
	store := find(t, objects, "ConfigMap", "ate-snapshot-store")
	if get(store, "data", "ATE_STORAGE_BACKEND") != "s3" {
		t.Errorf("the ConfigMap is not the settings': %v", store)
	}
	for _, kind := range [][2]string{{"DaemonSet", "atelet"}, {"Deployment", "ate-api-server"}} {
		o := find(t, objects, kind[0], kind[1])
		if s, _ := get(o, "spec", "template", "metadata", "annotations", "tenir.dev/snapshot-store-sha256").(string); len(s) != 64 {
			t.Errorf("%s carries no digest of the snapshot store: %q", kind[1], s)
		}
	}
	atelet := find(t, objects, "DaemonSet", "atelet")
	args := argsOf(container(t, atelet, "containers", "atelet"))
	for _, want := range []string{
		"--image-credential-provider-config=/run/image-credential-provider/config.yaml",
		"--image-credential-provider-bin-dir=/run/image-credential-provider/bin",
	} {
		if !contains(args, want) {
			t.Errorf("atelet has no %s: %v", want, args)
		}
	}
	paths := map[string]string{}
	volumes, _ := get(atelet, "spec", "template", "spec", "volumes").([]any)
	for _, v := range volumes {
		if p, ok := get(v, "hostPath", "path").(string); ok {
			paths[get(v, "name").(string)] = p
		}
	}
	if paths["image-credential-provider-bin"] != "/usr/libexec/kubelet-plugins" ||
		paths["image-credential-provider-config"] != "/etc/kubelet/credential-providers.yaml" {
		t.Errorf("atelet's credential provider volumes are not the settings': %v", paths)
	}
	mounts := names(container(t, atelet, "containers", "atelet")["volumeMounts"], "name")
	if !contains(mounts, "image-credential-provider-bin") || !contains(mounts, "image-credential-provider-config") {
		t.Errorf("atelet does not mount the credential provider: %v", mounts)
	}

	// `ate-setup deploy atelet` applies atelet.yaml itself: the ConfigMap
	// comes first there.
	raw, err := os.ReadFile(filepath.Join(dir, "atelet.yaml"))
	if err != nil {
		t.Fatal(err)
	}
	if first := documents(t, raw)[0]; first["kind"] != "ConfigMap" {
		t.Errorf("atelet.yaml does not start with the ConfigMap: %v", first["kind"])
	}
}

func TestTenirKindKeepsItsStore(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, nil)
	objects := render(t, dir, "kind")
	for _, c := range sidecars(t, objects) {
		backend := ""
		list, _ := c["env"].([]any)
		for _, e := range list {
			if get(e, "name") == "ATE_STORAGE_BACKEND" {
				backend, _ = get(e, "value").(string)
			}
		}
		if backend != "s3" {
			t.Errorf("a kind sidecar's backend is %q, not the overlay's s3", backend)
		}
	}
	for _, a := range argsOf(container(t, find(t, objects, "DaemonSet", "atelet"), "containers", "atelet")) {
		if strings.HasPrefix(a, "--image-credential-provider") {
			t.Errorf("kind's atelet has %s", a)
		}
	}
}

func TestTenirSettingsNeedBothPaths(t *testing.T) {
	dir := manifests(t)
	folder := t.TempDir()
	if err := os.WriteFile(filepath.Join(folder, "image-credential-provider-config"), []byte("/etc/x.yaml"), 0o644); err != nil {
		t.Fatal(err)
	}
	if out, err := exec.Command("sh", os.Getenv("TENIR_MANIFESTS"), folder, dir).CombinedOutput(); err == nil {
		t.Errorf("one path of two was taken: %s", out)
	}
}

// databaseClaim is the bundled PostgreSQL's volume claim, as postgres.yaml
// holds it. ate-setup applies that file by itself, outside any overlay.
func databaseClaim(t *testing.T, dir string) object {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join(dir, "postgres", "postgres.yaml"))
	if err != nil {
		t.Fatal(err)
	}
	claims, _ := get(find(t, documents(t, raw), "StatefulSet", "postgres"), "spec", "volumeClaimTemplates").([]any)
	for _, c := range claims {
		if get(c, "metadata", "name") == "data" {
			return c.(object)
		}
	}
	t.Fatal("postgres has no volume claim data")
	return nil
}

func TestTenirDatabaseVolumeIsUpstreamsWithoutASetting(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, nil)
	claim := databaseClaim(t, dir)
	if size := get(claim, "spec", "resources", "requests", "storage"); size != "500Gi" {
		t.Errorf("the database's volume claims %v, not upstream's 500Gi", size)
	}
	if class := get(claim, "spec", "storageClassName"); class != nil {
		t.Errorf("the database's volume names the StorageClass %v", class)
	}
}

func TestTenirDatabaseVolumeTakesTheSettingsSize(t *testing.T) {
	dir := manifests(t)
	tenirManifests(t, dir, map[string]string{"database-volume-size": "100Gi"})
	claim := databaseClaim(t, dir)
	if size := get(claim, "spec", "resources", "requests", "storage"); size != "100Gi" {
		t.Errorf("the database's volume claims %v, not the settings' 100Gi", size)
	}
	if modes, _ := get(claim, "spec", "accessModes").([]any); len(modes) != 1 || modes[0] != "ReadWriteOnce" {
		t.Errorf("the rest of the claim changed: %v", claim)
	}
}

func TestTenirDatabaseVolumeSizeMustBeASize(t *testing.T) {
	for _, size := range []string{"100 Gi", "100Gi\nstorageClassName: other", "a lot", "100Gi|", "100m"} {
		dir := manifests(t)
		folder := t.TempDir()
		if err := os.WriteFile(filepath.Join(folder, "database-volume-size"), []byte(size), 0o644); err != nil {
			t.Fatal(err)
		}
		if out, err := exec.Command("sh", os.Getenv("TENIR_MANIFESTS"), folder, dir).CombinedOutput(); err == nil {
			t.Errorf("the size %q was taken: %s", size, out)
		}
	}
}
