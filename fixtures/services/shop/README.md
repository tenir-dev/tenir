# The shop

A sample service for Tenir's tests of services: a small HTTP server that keeps nothing between requests. It is a plain image, with nothing of Tenir's inside it. One image is two services: the **checkout**, and the **cart**, which calls the checkout, so that a test has a real service that calls another.

## The paths

| Request | Who has it | Answer |
| --- | --- | --- |
| `GET /healthz` | both | 200 once it takes requests. The ready path. |
| `GET /browse` | checkout | `{"goods", "version", "copy"}` |
| `POST /pay` with `{"order": "test-0001"}` | checkout | `{"paid": true, "order", "version", "copy"}`. 415 unless the body is sent as `application/json`, 400 without an order, 503 without `PAY_HOST` or `PAY_KEY`, and 502 when it does not reach that host over TLS. |
| `GET /order` | cart | What the checkout answered to `/browse`, status and body. 502 when it did not answer. |

Every answer, a refusal too, has the headers `Shop-Version` and `Shop-Copy`: the version and the name of the copy that answered, which in Kubernetes is the pod's name. So a caller can count who answered. A cart's answer has the cart's in the headers and the checkout's in the body. The cart opens a connection for each order.

To be paid, the shop opens one TLS connection to the bank, whose certificate is checked, and which is closed again. Nothing is sent over it. The key has to be there, and the shop never sends it, prints it or answers with it.

## The settings

| Variable | What it says | Without it |
| --- | --- | --- |
| `PORT` | The port it listens on. | `8080` |
| `ROLE` | `checkout` or `cart`. | `checkout` |
| `CHECKOUT` | For a cart: the checkout's address, such as `http://checkout`. | a cart does not start |
| `PAY_HOST` | For a checkout: the bank's host, which it reaches for `/pay`, with a port when that is not 443. | `/pay` answers 503 |
| `PAY_KEY` | For a checkout: the key for that host. Any text will do. | `/pay` answers 503 |
| `VERSION` | The version its answers name. | the image's: `1.0`, or the build argument `VERSION` |

The certificates it trusts are those of the image's base. `SSL_CERT_FILE` names another file, for a bank of a test's own.

## The faults

Each is a plain variable, and without it the shop does not have the fault. A value that the shop cannot use stops it at its start with a sentence that names the variable.

| Variable | The fault |
| --- | --- |
| `START_AFTER=20s` | Slow to start: every path answers 503 until then. |
| `ANSWER_AFTER=500ms` | Slow to answer: `/browse`, `/pay` and `/order` wait that long before the first byte. |
| `CPU_PER_ANSWER=50ms` | Each of those answers uses that much CPU time. Under a CPU limit, answers get slower the more of them there are at once. |
| `WRONG_ANSWERS=status` | They answer 500. |
| `WRONG_ANSWERS=body` | They answer 200, without anything that was asked for. |
| `HOLD_MIB=200` | It holds that many MiB of memory from its start on. |
| `HANG_PATH=/fault/hang` | A `POST` to this path is answered, and from then on the copy takes connections and answers nothing, `/healthz` too, until it is started again. The path begins with `/fault/`. |
| `MEMORY_PATH=/fault/memory` | A `POST` to this path is answered, and from then on the copy takes 16 MiB more every 50 milliseconds, until it is killed. Give the copy a memory limit first. The path begins with `/fault/`. |
| `ON_SIGTERM=stop` | On SIGTERM it stops at once, and the answers it has begun are cut. Without it, or with `finish`, it lets go of the connections that callers keep open (two seconds of answers with `Connection: close`), then takes no new one, finishes the answers it has begun within 20 seconds, and ends with status 0. |

`/healthz` has none of the faults of an answer, so a copy that is slow or wrong still counts as ready.

## The image

It is `scratch` with one binary and the certificates, for the user `10001:10001`. The binary is its own `HEALTHCHECK`, since the image has no shell. Its labels carry two scenarios, `browse` and `pay`, and a pass rule, in the form that Tenir is to read for a service. It runs no service yet, so nothing reads them today. `pay` is marked `during: proof`: an order is to be paid only while a version is proven.

## Build and run

```sh
docker build -t shop fixtures/services/shop
docker run --rm -p 8080:8080 shop

curl -i localhost:8080/browse
```

Two versions of one source are two builds: `--build-arg VERSION=2.0`.

Without Docker, from this folder: `go test ./...`, then `go run .`.

[`fixtures/services/plain.sh`](../plain.sh) builds the image and runs it as plain containers, the cart beside the checkout. CI runs that script and `go test` (job `samples`). Nothing pushes the image.
