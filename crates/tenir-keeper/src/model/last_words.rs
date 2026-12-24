// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the log of a model server says of its end.
//!
//! vLLM runs its engine in a process of its own. When that fails, the engine
//! logs its exception, and then the server's first process ends with one that
//! only points up at it, below a long traceback. So the last line of the log is
//! rarely the useful one.
//!
//! Three ends are known by their words, since a team can act on each. They are
//! those of vLLM v0.26.0, which the image of the pack `kserve` runs, of the
//! Transformers that reads the model's configuration for it, of PyTorch, and of
//! safetensors, which reads the files. As little of each is looked for as tells
//! it from every other. A line that is none of them is said as it is.

use std::sync::LazyLock;

use regex::Regex;

/// How a server ended, as far as its log tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    /// It does not know the model's architecture.
    Architecture,
    /// The model does not fit into the memory of its GPUs.
    GpuMemory,
    /// A file of the model is missing or cannot be read.
    Files,
    /// The log does not tell in words that are known.
    Other,
}

/// Words that all have to be in one line, and the end that they tell.
const KNOWN: [(&[&str], End); 14] = [
    // vllm/model_executor/models/registry.py
    (
        &["Model architectures [", "are not supported for now"],
        End::Architecture,
    ),
    (
        &["Model architecture ", "is not supported anymore"],
        End::Architecture,
    ),
    (
        &["Model architecture ", "is not supported in-tree anymore"],
        End::Architecture,
    ),
    // transformers/models/auto/configuration_auto.py
    (
        &["Transformers does not recognize this architecture"],
        End::Architecture,
    ),
    // vllm/v1/core/kv_cache_utils.py
    (
        &["No available memory for the cache blocks"],
        End::GpuMemory,
    ),
    (
        &["larger than the available KV cache memory"],
        End::GpuMemory,
    ),
    // vllm/v1/worker/gpu_model_runner.py, and PyTorch itself
    (
        &["Failed to load model - not enough GPU memory"],
        End::GpuMemory,
    ),
    (&["CUDA out of memory"], End::GpuMemory),
    // vllm/model_executor/model_loader
    (
        &["Weight files referenced in index but missing"],
        End::Files,
    ),
    (&["Cannot find any model weights with"], End::Files),
    (&["Following weights were not initialized from"], End::Files),
    // vllm/transformers_utils/config.py
    (
        &["Could not detect config format for no config file found"],
        End::Files,
    ),
    (
        &["Invalid repository ID or local directory specified"],
        End::Files,
    ),
    // safetensors/bindings/python/src/lib.rs
    (&["Error while deserializing header"], End::Files),
];

/// Where the advice for whoever starts vLLM by hand begins in such a line: its
/// flags are not a team's to set.
const ADVICE: [&str; 6] = [
    " Try ",
    " See ",
    " Please ",
    " This could be",
    " Supported architectures",
    " With config_format",
];

/// What the first process says last: that the engine did not start, and that
/// the reason is above.
const POINTS_UP: &str = "Engine core initialization failed";

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("the pattern"));
    };
}

pattern!(COLOUR, r"\x1b\[[0-9;]*m");
// The process that writes, then the level, the time and the place in the code.
pattern!(
    BEFORE,
    r"^(?:\([^()]* pid=\d+\) ?)?(?:(?:DEBUG|INFO|WARNING|ERROR|CRITICAL) \d\d-\d\d \d\d:\d\d:\d\d \[[^\]]*\] ?)?"
);
// The last line of a Python traceback.
pattern!(
    RAISED,
    r"^(?:\w+\.)*\w*(?:Error|Exception|Interrupt|Exit)\b(?:: .|$)"
);
// The other lines of one.
pattern!(
    TRACE,
    r#"^(?:Traceback \(|File "|[\^~]+$|During handling of|The above exception)"#
);

/// How the server whose log ends with `log` ended, and the line that says it:
/// one that is known, or the last exception, or the last line that says
/// something. Nothing for a log without one.
pub(super) fn read(log: &str) -> Option<(End, String)> {
    let lines: Vec<String> = log
        .lines()
        .map(|line| {
            let line = COLOUR.replace_all(line, "");
            BEFORE.replace(&line, "").trim().to_owned()
        })
        .filter(|line| !line.is_empty())
        .collect();
    let known = |line: &String| {
        let of = |(words, _): &&(&[&str], End)| words.iter().all(|w| line.contains(w));
        KNOWN.iter().find(of).map(|(_, end)| *end)
    };
    if let Some(found) = lines
        .iter()
        .rev()
        .find_map(|line| Some((known(line)?, without_advice(line))))
    {
        return Some(found);
    }
    let last = |takes: &dyn Fn(&str) -> bool| {
        let mut lines = lines.iter().rev();
        lines.find(|l| takes(l)).cloned()
    };
    last(&|l| RAISED.is_match(l) && !l.contains(POINTS_UP))
        .or_else(|| last(&|l| !TRACE.is_match(l) && !l.contains(POINTS_UP)))
        .or_else(|| last(&|_| true))
        .map(|line| (End::Other, line))
}

/// The sentences of `line` before its advice.
fn without_advice(line: &str) -> String {
    let ends = ADVICE.iter().filter_map(|advice| {
        let at = line.find(&format!(".{advice}"))?;
        Some(at + 1)
    });
    ends.min().map_or(line, |end| &line[..end]).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The end of a log as vLLM v0.26.0 writes it: the engine's exception with
    /// its traceback, then the first process's own, which ends the log.
    fn log(said: &str) -> String {
        let mut lines = Vec::new();
        let engine = "(EngineCore pid=271) ERROR 12-24 11:12:13 [core.py:1330]";
        lines.push(format!("{engine} EngineCore failed to start."));
        lines.push(format!("{engine} Traceback (most recent call last):"));
        lines.push(format!(
            "{engine}   File \"/opt/vllm/vllm/v1/engine/core.py\", line 1304, in run_engine_core"
        ));
        for line in said.lines() {
            lines.push(format!("{engine} {line}"));
        }
        lines.push("(APIServer pid=1) Traceback (most recent call last):".into());
        lines.push("(APIServer pid=1)     raise RuntimeError(".into());
        lines.push("(APIServer pid=1) RuntimeError: Engine core initialization failed. See root cause above. Failed core proc(s): {'EngineCore': 1}".into());
        lines.join("\n")
    }

    #[test]
    fn three_ends_are_known_by_the_words_of_what_the_server_runs() {
        for (said, end) in [
            // vllm/model_executor/models/registry.py:1092, :1100, :1106
            (
                "ValueError: Model architecture QWenLMHeadModel was supported in vLLM until v0.23.0, and is not supported anymore. Please use an older version of vLLM if you want to use this model architecture.",
                End::Architecture,
            ),
            (
                "ValueError: Model architecture BartModel is not supported in-tree anymore. Please install the plugin at https://github.com/vllm-project/bart-plugin if you want to use this model architecture.",
                End::Architecture,
            ),
            (
                "ValueError: Model architectures ['NewForCausalLM'] are not supported for now. Supported architectures: dict_keys(['AfmoeForCausalLM'])",
                End::Architecture,
            ),
            // transformers/models/auto/configuration_auto.py
            (
                "ValueError: The checkpoint you are trying to load has model type `new` but Transformers does not recognize this architecture. This could be because of an issue with the checkpoint, or because your version of Transformers is out of date.",
                End::Architecture,
            ),
            // vllm/v1/core/kv_cache_utils.py:759, :779
            (
                "ValueError: No available memory for the cache blocks. Try increasing `gpu_memory_utilization` when initializing the engine.",
                End::GpuMemory,
            ),
            (
                "ValueError: To serve at least one request with the model's max seq len (40960), (5.62 GiB KV cache is needed, which is larger than the available KV cache memory (3.91 GiB). Based on the available memory, the estimated maximum model length is 28480.",
                End::GpuMemory,
            ),
            // vllm/v1/worker/gpu_model_runner.py:5338, :6237, and PyTorch
            (
                "Failed to load model - not enough GPU memory. Try lowering --gpu-memory-utilization to free memory for weights, increasing --tensor-parallel-size, or using --quantization.",
                End::GpuMemory,
            ),
            (
                "torch.OutOfMemoryError: CUDA out of memory. Tried to allocate 594.00 MiB. GPU 0 has a total capacity of 22.03 GiB of which 465.00 MiB is free.",
                End::GpuMemory,
            ),
            // vllm/model_executor/model_loader/weight_utils.py:604 and
            // default_loader.py:239, :468
            (
                "FileNotFoundError: Weight files referenced in index but missing: {'/mnt/models/model-00002-of-00005.safetensors'}",
                End::Files,
            ),
            (
                "RuntimeError: Cannot find any model weights with `/mnt/models`",
                End::Files,
            ),
            (
                "ValueError: Following weights were not initialized from checkpoint: {'lm_head.weight'}",
                End::Files,
            ),
            // vllm/transformers_utils/config.py:712, :721
            (
                "ValueError: Could not detect config format for no config file found. With config_format 'auto', ensure your model has either config.json (HF format) or params.json (Mistral format).",
                End::Files,
            ),
            (
                "ValueError: Invalid repository ID or local directory specified: '/mnt/models'.\nPlease verify the following requirements:",
                End::Files,
            ),
            // safetensors/bindings/python/src/lib.rs:467
            (
                "safetensors_rust.SafetensorError: Error while deserializing header: incomplete metadata, file not fully covered",
                End::Files,
            ),
        ] {
            let (found, line) = read(&log(said)).unwrap();
            assert_eq!(found, end, "{said}");
            // What is said is what the server said, without its advice.
            assert!(said.starts_with(&line) && line.len() > 40, "{line}");
            assert!(!line.contains("Try ") && !line.contains("Please"), "{line}");
        }
    }

    #[test]
    fn another_end_is_said_by_its_last_exception_and_not_by_what_points_up_at_it() {
        let shared = "ValueError: Free memory on device cuda:0 (3.1/79.6 GiB) on startup is less than desired GPU memory utilization (0.92, 73.3 GiB).";
        let end = |line: &str| Some((End::Other, line.to_owned()));
        assert_eq!(read(&log(shared)), end(shared));
        // The shell, before any Python runs.
        assert_eq!(
            read("+ eval vllm serve\n/bin/bash: line 124: vllm: command not found\n"),
            end("/bin/bash: line 124: vllm: command not found")
        );
        // Coloured, as on a terminal, and with what Python says on its way out.
        assert_eq!(
            read(
                "\u{1b}[0;36m(EngineCore pid=9)\u{1b}[0;0m KeyError: 'rope'\nresource_tracker: There appear to be 1 leaked objects\n"
            ),
            end("KeyError: 'rope'")
        );
        // Nothing but the pointer is left of a log that was cut.
        let points = "RuntimeError: Engine core initialization failed. See root cause above.";
        assert_eq!(read(points), end(points));
        assert_eq!(read(" \n\n"), None);
    }
}
