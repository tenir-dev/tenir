# Reports of a model's proof

What [inference-perf](https://github.com/kubernetes-sigs/inference-perf) `v0.7.1` wrote as `stage_0_lifecycle_metrics.json`, each file as it was. The file `<name>-turns.json` beside each is its `per_request_lifecycle_metrics.json` of the same run: when each request was due, sent and done. The tests of `crates/tenir-keeper/src/model/proof/` read them.

**No model answered.** The requests went to a stand-in on the same machine, over TLS, on 24 December 2026: a small HTTP server that waits 200 ms, then streams as many tokens as it is asked for, one each 20 ms, and gives their number at the end. inference-perf ran as Tenir's Job starts it, so the two classes of `together-*` began at the same time. So the counts, the labels and the form of these reports are inference-perf's own, and their times say nothing of any model or GPU. The prompts were made with a tokenizer of 8,000 words that was trained for this.

What inference-perf was told is what Tenir's code writes for the model `growth/answers` of `records/trees/models-proving`: the snapshot of the test `what_the_fixture_s_reports_were_made_with`. Four values were other ones: the address, the tokenizer's folder, the folder for the report and the seed of the prompts. The class `talk` is in that test alone.

| Report | Told | What the stand-in did |
| --- | --- | --- |
| `chat-1.json` | `chat-1` | One first token in 100 took 1.2 seconds, over the promised second |
| `chat-2.json` | `chat-2` | One in 20 did |
| `batch-1.json` | `batch-1` | Nothing else |
| `together-chat.json`, `together-batch.json` | the same names, at the same time | One first token in 150 took 1.2 seconds |
| `no-room.json` | `chat-4` | It refused one request in 10 with the status 429 |
| `no-answer.json` | `chat-4` | It never answered one request in 10 |
| `refused.json` | `chat-4` | It refused all with the status 401 |
| `unreached.json` | `chat-4` | It was not there |
| `chat-held-back.json` | `chat-2` | Nothing else. The load generator was held back instead: once its prompts were made, its processes were stopped for 3 seconds of every 3.5 |
| `talk-slow.json` | `talk` | A slow server: 2 seconds to the first token, 100 ms for each next one |
| `talk-held-back.json` | `talk` | Nothing else. The load generator was held back in the same way |
| `talk-held-later.json` | `talk` | The same, from 15 seconds after its prompts were made, when each conversation had begun |
