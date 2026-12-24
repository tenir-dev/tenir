// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! What the log of a model server says of its end.
//!
//! vLLM runs its engine in a process of its own. When that fails, the engine
//! logs its exception, and then the server's first process ends with one that
//! only points up at it, below a long traceback. So the last line of the log is
//! rarely the useful one.
//!
//! Four ends are known by their words, since someone can act on each. They are
//! those of vLLM v0.26.0, which the image of the pack `kserve` runs, of the
//! Transformers that reads the model's configuration for it, of PyTorch, and of
//! safetensors, which reads the files. As little of each is looked for as tells
//! it from every other. A line that is none of them is said as it is.
//!
//! The fetch of the files in the server's own pod is KServe v0.21.0's. Its last
//! line is KServe's guess, which speaks of a sign-in for a model that is not
//! there too. What the hub answered is above it, in the words of
//! huggingface_hub 0.32.4 ([`of_a_fetch`]).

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
    /// It cannot use the GPUs of its node.
    Driver,
    /// The log does not tell in words that are known.
    Other,
}

/// Why the fetch in a server's pod ended, as far as its log tells, or how the
/// cluster says that it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fetch {
    /// The model is open only to accounts that were given access.
    Access,
    /// The hub does not take the token.
    Token,
    /// The hub shows no such model, or not without a sign-in.
    Gone,
    /// The model has no such commit any more.
    Revision,
    /// The hub closed the model to everyone.
    Closed,
    /// The disk that the files go to is full.
    Disk,
    /// It took more memory than it has, and was killed.
    Memory,
    /// It did not get the files, and may the next time.
    Passes,
}

/// Words that all have to be in one line, and the end that they tell.
const KNOWN: [(&[&str], End); 17] = [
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
    // vllm/config/device.py, and PyTorch, as vLLM's own documents quote it
    (&["Failed to infer device type"], End::Driver),
    (&["No CUDA GPUs are available"], End::Driver),
    (
        &["The NVIDIA driver on your system is too old"],
        End::Driver,
    ),
];

/// The same for a fetch: huggingface_hub/utils/_http.py, and the kernel's
/// words for a disk that is full.
const OF_A_FETCH: [(&str, Fetch); 6] = [
    ("Cannot access gated repo for url", Fetch::Access),
    ("Invalid credentials in Authorization header", Fetch::Token),
    ("Repository Not Found for url", Fetch::Gone),
    ("Revision Not Found for url", Fetch::Revision),
    ("Access to this resource is disabled", Fetch::Closed),
    ("No space left on device", Fetch::Disk),
];

/// What a server logs once it has read the model and answers: uvicorn/lifespan/on.py.
const STARTED: &str = "Application startup complete.";

/// Where the advice for whoever starts vLLM by hand begins in such a line: its
/// flags are not a team's to set.
const ADVICE: [&str; 7] = [
    " Try ",
    " See ",
    " Please ",
    " This could be",
    " Supported architectures",
    " With config_format",
    " please set the environment",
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

// Where Pydantic's own notes on a value begin.
pattern!(NOTES, r" \[type=\w+,");
// What a cache that is too small would do for: vllm/v1/core/kv_cache_utils.py.
pattern!(HOLDS, r"the estimated maximum model length is (\d+)");

fn lines(log: &str) -> Vec<String> {
    log.lines()
        .map(|line| {
            let line = COLOUR.replace_all(line, "");
            BEFORE.replace(&line, "").trim().to_owned()
        })
        .filter(|line| !line.is_empty())
        .collect()
}

/// Whether the server whose log this is had come up before it ended.
pub(super) fn had_started(log: &str) -> bool {
    log.lines().any(|line| line.trim_end().ends_with(STARTED))
}

/// The most tokens of prompt and answer together that the server says its GPUs
/// hold, where it says that.
pub(super) fn holds(said: &str) -> Option<u32> {
    HOLDS.captures(said)?[1].parse().ok()
}

/// Why the fetch whose log ends with `log` ended, and the line that says it.
pub(super) fn of_a_fetch(log: &str) -> Option<(Fetch, String)> {
    let lines = lines(log);
    let known = lines.iter().rev().find_map(|line| {
        let mut known = OF_A_FETCH.iter();
        let (_, why) = known.find(|(words, _)| line.contains(words))?;
        Some((*why, line.clone()))
    });
    known.or_else(|| Some((Fetch::Passes, read(log)?.1)))
}

/// How the server whose log ends with `log` ended, and the line that says it:
/// one that is known, or the last exception, or the last line that says
/// something. Nothing for a log without one.
pub(super) fn read(log: &str) -> Option<(End, String)> {
    let lines = lines(log);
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
        let at = lines.iter().rposition(|l| takes(l))?;
        Some(with_its_reason(&lines[at..]))
    };
    last(&|l| RAISED.is_match(l) && !l.contains(POINTS_UP))
        .or_else(|| last(&|l| !TRACE.is_match(l) && !l.contains(POINTS_UP)))
        .or_else(|| last(&|_| true))
        .map(|line| (End::Other, line))
}

/// The first of `lines`. Pydantic's says only that a setting is wrong: which
/// one, and why, are on the next, and its notes on the value come last there.
fn with_its_reason(lines: &[String]) -> String {
    let (first, rest) = lines.split_first().expect("the line that was found");
    if !first.contains(" validation error") {
        return first.clone();
    }
    let rest = &rest[..rest.len().min(2)];
    let to = rest.iter().position(|l| NOTES.is_match(l)).unwrap_or(0);
    let mut said = first.clone();
    for line in rest.iter().take(to + 1) {
        said.push_str(": ");
        said.push_str(before_the_notes(line));
    }
    said
}

fn before_the_notes(line: &str) -> &str {
    NOTES
        .find(line)
        .map_or(line, |notes| &line[..notes.start()])
}

/// The sentences of `line` before its advice.
fn without_advice(line: &str) -> String {
    let line = before_the_notes(line);
    let ends = ADVICE.iter().filter_map(|advice| {
        // After a sentence, or after its last comma.
        let stop = line.find(&format!(".{advice}")).map(|at| at + 1);
        stop.or_else(|| line.find(&format!(",{advice}")))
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
    fn four_ends_are_known_by_the_words_of_what_the_server_runs() {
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
            // vllm/config/device.py:57, and PyTorch
            (
                "RuntimeError: Failed to infer device type, please set the environment variable `VLLM_LOGGING_LEVEL=DEBUG` to turn on verbose logging to help debug the issue.",
                End::Driver,
            ),
            ("RuntimeError: No CUDA GPUs are available", End::Driver),
        ] {
            let (found, line) = read(&log(said)).unwrap();
            assert_eq!(found, end, "{said}");
            // What is said is what the server said, without its advice.
            assert!(said.starts_with(&line) && line.len() > 39, "{line}");
            assert!(!line.contains("Try ") && !line.contains("Please"), "{line}");
        }
        let cache = "larger than the available KV cache memory (3.91 GiB). Based on the available memory, the estimated maximum model length is 28480.";
        assert_eq!(holds(cache), Some(28480));
        assert_eq!(holds("CUDA out of memory"), None);
    }

    /// Pydantic, which checks vLLM's settings, names the wrong one below the
    /// line with its exception.
    #[test]
    fn a_setting_that_is_refused_is_said_with_the_line_after_it() {
        let said = |lines: &str| read(&log(lines)).unwrap();
        let further =
            "    For further information visit https://errors.pydantic.dev/2.12/v/value_error";
        assert_eq!(
            said(&format!(
                "pydantic_core._pydantic_core.ValidationError: 1 validation error for ModelConfig\n  Value error, User-specified max_model_len (8192) is greater than the derived max_model_len (4096). [type=value_error, input_value=ArgsKwargs((), {{'model': '/mnt/models'}}), input_type=ArgsKwargs]\n{further}"
            )),
            (
                End::Other,
                "pydantic_core._pydantic_core.ValidationError: 1 validation error for ModelConfig: Value error, User-specified max_model_len (8192) is greater than the derived max_model_len (4096).".to_owned()
            )
        );
        assert_eq!(
            said(&format!(
                "pydantic_core._pydantic_core.ValidationError: 1 validation error for CacheConfig\ngpu_memory_utilization\n  Input should be greater than 0 [type=greater_than, input_value=0, input_type=int]\n{further}"
            ))
            .1,
            "pydantic_core._pydantic_core.ValidationError: 1 validation error for CacheConfig: gpu_memory_utilization: Input should be greater than 0"
        );
        // One of the known ends inside it is still that one.
        let (end, line) = said(
            "pydantic_core._pydantic_core.ValidationError: 1 validation error for ModelConfig\n  Value error, Model architectures ['NewForCausalLM'] are not supported for now [type=value_error, input_value=1, input_type=int]",
        );
        assert_eq!(end, End::Architecture);
        assert!(line.ends_with("for now"), "{line}");
    }

    /// The fetch in the server's pod, as KServe v0.21.0 logs it: the hub's
    /// answer (python/storage/kserve_storage/storage_errors.py:43), and then
    /// what KServe makes of it.
    #[test]
    fn a_fetch_that_ends_says_what_the_hub_answered() {
        let log = |answered: &str, guess: &str| {
            format!(
                "2026-12-24 11:12:13.123 1 storage.initializer ERROR [storage_errors.py:raise_storage_error():43] HuggingFace error for hf://acme/m:0a1b: 404 Client Error. (Request ID: Root=1-6a)\n\n{answered}\nTraceback (most recent call last):\n  File \"/storage-initializer/scripts/initializer-entrypoint\", line 21, in <module>\nRuntimeError: {guess}\n"
            )
        };
        let sign_in = "HuggingFace authentication failed. Set HF_TOKEN or request access to the gated repository.";
        for (answered, why) in [
            (
                "Cannot access gated repo for url https://huggingface.co/acme/m/resolve/0a1b/config.json.",
                Fetch::Access,
            ),
            (
                "Repository Not Found for url: https://huggingface.co/api/models/acme/m/revision/0a1b.",
                Fetch::Gone,
            ),
            (
                "Revision Not Found for url: https://huggingface.co/api/models/acme/m/revision/0a1b.",
                Fetch::Revision,
            ),
            ("Access to this resource is disabled.", Fetch::Closed),
            ("Invalid credentials in Authorization header", Fetch::Token),
            ("OSError: [Errno 28] No space left on device", Fetch::Disk),
        ] {
            let found = of_a_fetch(&log(answered, sign_in));
            assert_eq!(found, Some((why, answered.to_owned())));
        }
        let down = "Failed to connect to HuggingFace endpoint 'acme/m'.";
        assert_eq!(
            of_a_fetch(&log(
                "An error happened while trying to locate the files on the Hub",
                down
            )),
            Some((Fetch::Passes, format!("RuntimeError: {down}")))
        );
        assert_eq!(of_a_fetch(""), None);
    }

    #[test]
    fn a_server_that_had_come_up_is_told_from_one_that_had_not() {
        assert!(had_started(
            "(APIServer pid=1) INFO:     Started server process [1]\n(APIServer pid=1) INFO:     Application startup complete.\n(APIServer pid=1) KeyError: 'x'\n"
        ));
        assert!(!had_started(&log("ValueError: it is not")));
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
