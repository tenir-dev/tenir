#!/usr/bin/env python3
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""Records the API responses the collectors read, for crates/tenir-cluster/tests/collect.rs.

Each response is cut down to the fields the collectors read, so that pod
environments and other values never reach the repository.

usage: record.py <kubeconfig> <context> <note> > responses.json
"""

import json
import subprocess
import sys
import time

KUBECONFIG, CONTEXT, NOTE = sys.argv[1:4]
RUNNING_PODS = "status.phase!=Succeeded,status.phase!=Failed"
NAMESPACES = ["ate-system", "ax-system", "argocd", "flux-system"]
ASKED_GROUPS = ["certificates.k8s.io"]


def get(path):
    out = subprocess.run(
        ["kubectl", "--kubeconfig", KUBECONFIG, "--context", CONTEXT, "get", "--raw", path],
        check=True, capture_output=True, text=True,
    ).stdout
    return json.loads(out)


def pick(obj, *paths):
    """A copy of obj with only the dotted paths given."""
    out = {}
    for path in paths:
        source, target = obj, out
        keys = path.split(".")
        for key in keys[:-1]:
            if not isinstance(source, dict) or key not in source:
                break
            source = source[key]
            target = target.setdefault(key, {})
        else:
            if isinstance(source, dict) and keys[-1] in source:
                target[keys[-1]] = source[keys[-1]]
    return out


def items(body, cut):
    return {
        "apiVersion": body.get("apiVersion"),
        "kind": body.get("kind"),
        "metadata": pick(body.get("metadata", {}), "resourceVersion"),
        "items": [cut(item) for item in body.get("items", [])],
    }


def containers(spec, *fields):
    return [pick(c, "name", *fields) for c in spec.get("containers", [])]


def pod_template(item, *fields):
    template = item.get("spec", {}).get("template", {}).get("spec", {})
    cut = {"containers": containers(template, *fields)}
    if template.get("initContainers"):
        cut["initContainers"] = [pick(c, "name", *fields) for c in template["initContainers"]]
    return cut


def node(item):
    cut = pick(item, "metadata.name", "spec.providerID", "spec.unschedulable", "spec.taints",
               "status.allocatable.cpu", "status.allocatable.memory",
               "status.nodeInfo.architecture", "status.nodeInfo.kernelVersion", "status.nodeInfo.osImage",
               "status.nodeInfo.kubeletVersion", "status.nodeInfo.containerRuntimeVersion")
    labels = item.get("metadata", {}).get("labels", {})
    roles = {k: v for k, v in labels.items() if k.startswith("node-role.kubernetes.io/")}
    if roles:
        cut["metadata"]["labels"] = roles
    return cut


def pod(item):
    spec = item.get("spec", {})
    cut = pick(item, "metadata.name", "metadata.namespace", "status.phase", "spec.overhead")
    cut.setdefault("spec", {})["containers"] = [pick(c, "name", "resources.requests") for c in spec.get("containers", [])]
    if spec.get("initContainers"):
        cut["spec"]["initContainers"] = [pick(c, "name", "resources.requests") for c in spec["initContainers"]]
    return cut


def labelled(item, prefix, key="labels"):
    cut = pick(item, "metadata.name")
    found = {k: v for k, v in item.get("metadata", {}).get(key, {}).items() if k.startswith(prefix)}
    if found:
        cut["metadata"][key] = found
    return cut


def storage_class(item):
    cut = labelled(item, "storageclass.kubernetes.io/is-default-class", "annotations")
    cut["provisioner"] = item.get("provisioner")
    return cut


def workload(item, status_fields):
    cut = pick(item, "metadata.name", "metadata.namespace", "spec.replicas", *status_fields)
    cut.setdefault("spec", {})["template"] = {"spec": pod_template(item, "image")}
    cut["spec"].setdefault("selector", {})
    return cut


responses = {"_recorded": {"at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "note": NOTE}}
responses["/version"] = get("/version")
responses["/apis"] = get("/apis")
for group in responses["/apis"]["groups"]:
    if group["name"] in ASKED_GROUPS:
        for version in group["versions"]:
            path = f"/apis/{version['groupVersion']}"
            responses[path] = get(path)
responses["/api/v1/nodes"] = items(get("/api/v1/nodes"), node)
responses[f"/api/v1/pods?fieldSelector={RUNNING_PODS}"] = items(
    get(f"/api/v1/pods?fieldSelector={RUNNING_PODS.replace('!', '%21')}"), pod)
responses["/apis/storage.k8s.io/v1/storageclasses"] = items(get("/apis/storage.k8s.io/v1/storageclasses"), storage_class)
responses["/api/v1/namespaces"] = items(get("/api/v1/namespaces"), lambda i: labelled(i, "pod-security.kubernetes.io/"))
crds = get("/apis/apiextensions.k8s.io/v1/customresourcedefinitions")
responses["/apis/apiextensions.k8s.io/v1/customresourcedefinitions"] = {
    "apiVersion": "meta.k8s.io/v1",
    "kind": "PartialObjectMetadataList",
    "metadata": pick(crds.get("metadata", {}), "resourceVersion"),
    "items": [{"apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata",
               "metadata": pick(i, "metadata.name")["metadata"]} for i in crds["items"]],
}
for namespace in NAMESPACES:
    for kind, status in [("deployments", ["status.readyReplicas"]), ("statefulsets", ["status.readyReplicas"]),
                         ("daemonsets", ["status.desiredNumberScheduled", "status.numberReady"])]:
        path = f"/apis/apps/v1/namespaces/{namespace}/{kind}"
        responses[path] = items(get(path), lambda i, s=status: workload(i, s))

json.dump(responses, sys.stdout, indent=1, sort_keys=True)
print()
