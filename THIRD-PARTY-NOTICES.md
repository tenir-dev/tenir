# Third-party notices

Tenir includes code and data from the projects below. Each part keeps its own licence. The Rust crates that Tenir depends on through Cargo keep theirs too, and `cargo deny check` checks them against `deny.toml`.

## Stakpak's secret detection

`crates/tenir-secrets/src/gitleaks.rs`, `additional_rules.toml` and `privacy_rules.toml` are copied from `libs/shared/src/secrets` of Stakpak's agent, <https://github.com/stakpak/agent>, as they are at commit `5af27d09b4e9`. The rule files are unchanged but for one rule of `additional_rules.toml`, `url-embedded-passwords`, which no longer takes an image's digest after a URL for a password. In `gitleaks.rs`, each rule compiles its regexes the first time a text needs them, instead of every rule at the filter's first use, and no file records a rule whose regex doesn't compile: a test checks that every rule's does. `crates/tenir-secrets/src/lib.rs` is derived from that directory's `mod.rs`. The changes: one public function, `filter`, gives the redacted text and the findings. Its markers are numbered by rule in the order the secrets first appear, instead of drawn at random. Nothing restores the secrets.

That code is licensed under the Apache License, Version 2.0, whose text is at the end of this file.

## gitleaks' rules

`crates/tenir-secrets/src/gitleaks.toml` is gitleaks' default configuration, <https://github.com/gitleaks/gitleaks>, as Stakpak's agent carries it. It is licensed as follows.

```text
MIT License

Copyright (c) 2019 Zachary Rice

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Argo CD's manifests

`packs/argo-cd/upstream/install.yaml` is Argo CD v3.6.1's `manifests/install.yaml`, unchanged, from <https://github.com/argoproj/argo-cd>. It is licensed under the Apache License, Version 2.0; `packs/argo-cd/LICENSE` holds upstream's copy. The images it names are Argo CD's own, pulled from `quay.io/argoproj`.

## cert-manager's manifests

`packs/cert-manager/upstream/cert-manager.yaml` is the `cert-manager.yaml` of cert-manager v1.21.4's release, unchanged, from <https://github.com/cert-manager/cert-manager>. It is licensed under the Apache License, Version 2.0; `packs/cert-manager/LICENSE` holds upstream's copy. The images it names are cert-manager's own, pulled from `quay.io/jetstack`.

## KServe's manifests

The files under `packs/kserve/upstream/` are what three charts of KServe v0.21.0's release render, from <https://github.com/kserve/kserve>, unchanged and split by object. `packs/kserve/templates/inference-kinds.yaml` holds two custom resource definitions from the same charts, without their empty status: `InferencePool`, of the Gateway API Inference Extension, <https://github.com/kubernetes-sigs/gateway-api-inference-extension>, and `InferenceObjective`, of llm-d, <https://github.com/llm-d>. All are licensed under the Apache License, Version 2.0; `packs/kserve/LICENSE` holds KServe's copy. `packs/kserve/pack.yaml` names each chart and its checksum. The images they name are KServe's, pulled from Docker Hub, and llm-d's build of vLLM, pulled from `ghcr.io/llm-d`.

## KEDA's manifest

The files under `packs/keda/upstream/` are the `keda-2.21.2-core.yaml` of KEDA v2.21.2's release, from <https://github.com/kedacore/keda>, unchanged and split by object, without its `Namespace` and its ClusterRoles `keda:edit` and `keda:view`. It is licensed under the Apache License, Version 2.0; `packs/keda/LICENSE` holds upstream's copy. The images it names are KEDA's own, pulled from `ghcr.io/kedacore`.

## AX's manifests and API definitions

From AX, <https://github.com/google/ax>, at the commit the AX pack pins:

- `packs/ax/upstream/ax-server.yaml` and `packs/ax/upstream/postgres.yaml`, AX's manifests, with upstream's headers kept;
- `packs/ax/proto/pkg/apis/v1alpha1/`, AX's API definitions.

They are licensed under the Apache License, Version 2.0, Copyright 2026 Google LLC; `packs/ax/LICENSE` holds upstream's copy. `packs/ax/proto/SOURCES` records where each directory came from. `suite/packs/previous/ax/upstream/` holds the same two manifests at the older commit the end-to-end suite upgrades from, with `suite/packs/previous/ax/LICENSE`.

## metrics-server's manifest

`suite/cluster/metrics-server.yaml` is `components.yaml` of metrics-server v0.9.2, <https://github.com/kubernetes-sigs/metrics-server>, with the three changes that its first lines name. Only the end-to-end suite uses it. It is licensed under the Apache License, Version 2.0, whose text is at the end of this file.

## Agent Substrate's API definitions

From Agent Substrate, <https://github.com/agent-substrate/substrate>, at v1.0.1:

- `packs/ax/proto/api/ateapi/v1/`, Agent Substrate's API, which AX's API imports; `packs/ax/proto/api/LICENSE` holds upstream's licence;
- `packs/agent-substrate/proto/ateenv/v1alpha/`, the guest services a task serves through the router, with upstream's licence header in each file.

They are licensed under the Apache License, Version 2.0. `packs/agent-substrate/proto/SOURCES` records where they came from.

## Google APIs

`packs/ax/proto/google/rpc/status.proto` is from <https://github.com/googleapis/googleapis> at commit `522718bbfa021898d68b0def02253df9cd6a86c1`, licensed under the Apache License, Version 2.0; `packs/ax/proto/google/LICENSE` holds upstream's copy.

## Images Tenir builds from other projects' source

Tenir's pack workflows build these images from upstream source and publish them, each with upstream's licence inside the image and the standard OCI labels naming the source, the revision and the licence:

| Image | Built from | Licence | Licence file in the image |
| --- | --- | --- | --- |
| `ax-server`, `ax-task-runner`, `ax-cli`, `ax-runner-layer` | AX at the pinned commit (`.github/workflows/pack-ax.yml`) | Apache-2.0 | `/usr/local/share/licenses/ax/LICENSE` |
| `agent-substrate-installer` | `ate-setup` and `kubectl-ate` from Agent Substrate v1.0.1 (`packs/agent-substrate/installer/Dockerfile`) | Apache-2.0 | `/usr/local/share/licenses/agent-substrate/LICENSE` |

Their base images, pinned by digest in the Dockerfiles (Alpine Linux and the Python image), and the images the packs pull unchanged from their publishers (Agent Substrate's, Argo CD's, PostgreSQL's, cert-manager's, KServe's, llm-d's, Envoy's, Prometheus's, KEDA's), keep their own licences.

## The Apache License, Version 2.0

The text of the licence of Stakpak's code, as Stakpak's agent carries it.

```text
                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [2026] [Stakpak, Inc]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
```
