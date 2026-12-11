//! The tasks of this repository. Each CI step runs one of them.

use crate::{SELF_CHECK, Step, Task};

/// The tasks, in the order of `cargo xtask list`.
pub const TASKS: &[Task] = &[
    Task {
        name: "fmt",
        about: "Check the format of each crate.",
        steps: &[Step::Cargo(&["fmt", "--all", "--check"])],
    },
    Task {
        name: "clippy",
        about: "Lint each target with warnings denied.",
        steps: &[Step::Cargo(&[
            "clippy",
            "--locked",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])],
    },
    Task {
        name: "self-check",
        about: "Lint and test the xtask crate: the task table and the CI guards.",
        steps: SELF_CHECK,
    },
    Task {
        name: "test",
        about: "Run each test, doc tests too. Do not stop at the first failure.",
        steps: &[Step::Cargo(&["test", "--locked", "--no-fail-fast"])],
    },
    Task {
        name: "examples",
        about: "Run the fleet and cluster examples. They start real Autumn processes and check each step.",
        steps: &[
            Step::Cargo(&["run", "--locked", "--example", "fleet"]),
            Step::Cargo(&["run", "--locked", "--example", "cluster"]),
        ],
    },
    Task {
        name: "doc",
        about: "Build the API docs with warnings denied.",
        steps: &[Step::CmdEnv(
            "warnings",
            &[("RUSTDOCFLAGS", "-D")],
            &["cargo", "doc", "--locked", "--no-deps"],
        )],
    },
    Task {
        name: "coverage",
        about: "Run the tests with coverage. Fail under 85% of the lines.",
        steps: &[Step::Cargo(&[
            "llvm-cov",
            "--locked",
            "--fail-under-lines",
            "85",
            "--summary-only",
        ])],
    },
    Task {
        name: "pre-commit",
        about: "Run fmt, clippy and test. The git hook runs this task.",
        steps: &[Step::Task("fmt"), Step::Task("clippy"), Step::Task("test")],
    },
];

/// The tasks of `cargo xtask ci`, in the order of the CI jobs.
pub const CI: &[&str] = &[
    "fmt",
    "clippy",
    "self-check",
    "test",
    "examples",
    "doc",
    "coverage",
];

/// The tasks that only run locally. CI does not run them.
pub const LOCAL: &[&str] = &["pre-commit"];
