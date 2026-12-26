#!/usr/bin/env python3
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""Renders a service from a small state file, as one directory of JSON files.

    render.py <state.json> <image> <directory>

The state names the live version and, for each version, its bounds, whether
its callers are let in, and what its copies run with. `replicas: null` leaves
the count out of the Deployment; `autoscaler: false` renders no autoscaler.
"""

import json
import shutil
import sys
from pathlib import Path

NAMESPACE = "tenir-services-shop"
NAME = "checkout"
PORT = 8080


def labels(version):
    return {"tenir.dev/service": NAME, "tenir.dev/version": version}


def meta(name, version=None):
    return {
        "name": name,
        "namespace": NAMESPACE,
        "labels": labels(version) if version else {"tenir.dev/service": NAME},
    }


def deployment(version, spec, image):
    sleep = spec.get("sleep", 10)
    probe = {"httpGet": {"path": "/healthz", "port": PORT}, "timeoutSeconds": 1}
    container = {
        "name": "service",
        "image": image,
        "imagePullPolicy": "Never",
        "ports": [{"name": "http", "containerPort": PORT}],
        "env": [{"name": "PORT", "value": str(PORT)}, {"name": "VERSION", "value": version}]
        + [{"name": k, "value": v} for k, v in sorted(spec.get("env", {}).items())],
        "resources": {
            "requests": {"cpu": spec.get("cpu", "50m"), "memory": spec.get("memory", "32Mi")},
            "limits": {"cpu": spec.get("cpuLimit", "500m"), "memory": spec.get("memory", "32Mi")},
        },
        "startupProbe": {**probe, "periodSeconds": 1, "failureThreshold": 60},
        "readinessProbe": {**probe, "periodSeconds": 2, "failureThreshold": 2},
        "livenessProbe": {**probe, "periodSeconds": 10, "failureThreshold": 6},
        "securityContext": {
            "allowPrivilegeEscalation": False,
            "capabilities": {"drop": ["ALL"]},
        },
    }
    if sleep:
        container["lifecycle"] = {"preStop": {"sleep": {"seconds": sleep}}}
    template_meta = {"labels": labels(version)}
    if spec.get("restarted"):
        template_meta["annotations"] = {"tenir.dev/restarted": spec["restarted"]}
    result = {
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": meta(f"{NAME}-{version}", version),
        "spec": {
            "revisionHistoryLimit": 1,
            "strategy": {"rollingUpdate": {"maxSurge": 1, "maxUnavailable": 0}},
            "selector": {"matchLabels": labels(version)},
            "template": {
                "metadata": template_meta,
                "spec": {
                    "serviceAccountName": "service",
                    "automountServiceAccountToken": False,
                    "enableServiceLinks": False,
                    "terminationGracePeriodSeconds": sleep + 30,
                    "securityContext": {
                        "runAsNonRoot": True,
                        "seccompProfile": {"type": "RuntimeDefault"},
                    },
                    "topologySpreadConstraints": [
                        {
                            "maxSkew": 1,
                            "topologyKey": "kubernetes.io/hostname",
                            "whenUnsatisfiable": "ScheduleAnyway",
                            "labelSelector": {"matchLabels": labels(version)},
                            "matchLabelKeys": ["pod-template-hash"],
                        }
                    ],
                    "containers": [container],
                },
            },
        },
    }
    if spec.get("replicas") is not None:
        result["spec"]["replicas"] = spec["replicas"]
    if spec.get("autoscaler", True):
        result["metadata"]["annotations"] = {
            "argocd.argoproj.io/ignore-differences": "jsonPointers:\n- /spec/replicas\n"
        }
    return result


def autoscaler(version, spec):
    return {
        "apiVersion": "autoscaling/v2",
        "kind": "HorizontalPodAutoscaler",
        "metadata": meta(f"{NAME}-{version}", version),
        "spec": {
            "scaleTargetRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": f"{NAME}-{version}"},
            "minReplicas": spec["min"],
            "maxReplicas": spec["max"],
            "metrics": [
                {
                    "type": "Resource",
                    "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 70}},
                }
            ],
        },
    }


def service(name, version):
    return {
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": meta(name),
        "spec": {"selector": labels(version), "ports": [{"name": "http", "port": 80, "targetPort": PORT}]},
    }


def policy(version, spec, callers):
    into = [{"podSelector": {"matchLabels": {"tenir.dev/scenario-of": NAME}}}]
    if spec.get("open"):
        into += callers
    return {
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": meta(f"{NAME}-{version}", version),
        "spec": {
            "podSelector": {"matchLabels": labels(version)},
            "policyTypes": ["Ingress", "Egress"],
            "ingress": [{"from": into, "ports": [{"protocol": "TCP", "port": PORT}]}],
            "egress": [
                {
                    "to": [
                        {
                            "namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "kube-system"}},
                            "podSelector": {"matchLabels": {"k8s-app": "kube-dns"}},
                        }
                    ],
                    "ports": [{"protocol": "UDP", "port": 53}, {"protocol": "TCP", "port": 53}],
                },
                {
                    "to": [
                        {
                            "ipBlock": {
                                "cidr": "0.0.0.0/0",
                                "except": [
                                    "10.0.0.0/8",
                                    "172.16.0.0/12",
                                    "192.168.0.0/16",
                                    "100.64.0.0/10",
                                    "169.254.0.0/16",
                                    "127.0.0.0/8",
                                ],
                            }
                        }
                    ],
                    "ports": [{"protocol": "TCP", "port": 443}],
                },
            ],
        },
    }


def budget(version):
    return {
        "apiVersion": "policy/v1",
        "kind": "PodDisruptionBudget",
        "metadata": meta(f"{NAME}-{version}", version),
        "spec": {"maxUnavailable": 1, "selector": {"matchLabels": labels(version)}},
    }


def main():
    state = json.loads(Path(sys.argv[1]).read_text())
    image, directory = sys.argv[2], Path(sys.argv[3])
    callers = state.get("callers") or [
        {"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "web"}}}
    ]
    objects = {}
    for version, spec in state["versions"].items():
        objects[f"{version}-deployment"] = deployment(version, spec, image)
        if spec.get("autoscaler", True):
            objects[f"{version}-autoscaler"] = autoscaler(version, spec)
        objects[f"{version}-policy"] = policy(version, spec, callers)
        if spec["min"] > 1:
            objects[f"{version}-budget"] = budget(version)
    objects["service"] = service(NAME, state["live"])
    if state.get("candidate"):
        objects["candidate"] = service(f"{NAME}-candidate", state["candidate"])
    shutil.rmtree(directory, ignore_errors=True)
    directory.mkdir(parents=True)
    for name, value in objects.items():
        (directory / f"{name}.json").write_text(json.dumps(value, indent=2) + "\n")


main()
