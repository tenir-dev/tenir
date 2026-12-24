# Reports of a model's proof

What [inference-perf](https://github.com/kubernetes-sigs/inference-perf) `v0.7.1` wrote as `stage_0_lifecycle_metrics.json`, each file as it was. The tests of `crates/tenir-keeper/src/model/proof/` read them.

**No model answered.** The requests went to a stand-in on the same machine, over TLS, on 24 December 2026: a small HTTP server that waits 200 ms, then streams as many tokens as it is asked for, one each 20 ms, and gives their number at the end. So the counts, the labels and the form of these reports are inference-perf's own, and their times say nothing of any model or GPU. The prompts were made with a tokenizer of 8,000 words that was trained for this.

What inference-perf was told is what Tenir's code writes for the model `growth/answers` of `records/trees/models-proving`: the snapshot of the test `what_the_fixture_s_reports_were_made_with`. Four values were other ones: the address, the tokenizer's folder, the folder for the report and the seed of the prompts.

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
