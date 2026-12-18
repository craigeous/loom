use crate::common;

use common::{CmdOutput, TempDir};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const WORKLOADS: &[&str] = &[
    "doc-fix",
    "localized-bug",
    "feature",
    "security",
    "architecture",
];
const MODES: &[&str] = &["loom", "single-agent"];

struct BenchHarness {
    _tmp: TempDir,
    out: PathBuf,
}

impl BenchHarness {
    fn new() -> Self {
        let tmp = TempDir::new("loom-wb-test");
        let out = tmp.path().join("out");
        Self { _tmp: tmp, out }
    }

    fn bench_script() -> PathBuf {
        common::repo_root().join("scripts/workflow-benchmark.sh")
    }

    fn out_str(&self) -> String {
        self.out.to_string_lossy().into_owned()
    }

    fn run_bench(&self, args: &[&str]) -> CmdOutput {
        let bash = common::test_bash();
        let script = Self::bench_script();
        let script_str = script.to_string_lossy().into_owned();
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push(script_str.as_str());
        full_args.extend_from_slice(args);
        common::run_cmd(&bash, &full_args, None, &[], None)
    }

    fn init(&self) {
        let out_s = self.out_str();
        let res = self.run_bench(&["init", &out_s]);
        assert_eq!(res.status, 0, "init failed:\n{}", res.combined);
    }

    fn record_path(&self, name: &str) -> PathBuf {
        self.out.join("records").join(format!("{name}.json"))
    }

    fn manifest_path(&self) -> PathBuf {
        self.out.join("manifest.json")
    }

    fn edit_json(path: &Path, f: impl FnOnce(&mut Value)) {
        let raw = fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let mut val: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
        f(&mut val);
        let serialized = serde_json::to_string_pretty(&val)
            .unwrap_or_else(|e| panic!("failed to serialize JSON for {}: {e}", path.display()));
        common::write_file(path, &format!("{serialized}\n"));
    }

    fn edit_record(&self, name: &str, f: impl FnOnce(&mut Value)) {
        Self::edit_json(&self.record_path(name), f);
    }

    fn edit_manifest(&self, f: impl FnOnce(&mut Value)) {
        Self::edit_json(&self.manifest_path(), f);
    }

    fn complete_record(&self, name: &str, wall: i64, extra: impl FnOnce(&mut Value)) {
        self.edit_record(name, |val| {
            let obj = val.as_object_mut().expect("record JSON must be an object");
            obj.insert("status".to_string(), json!("success"));
            obj.insert(
                "timestamps".to_string(),
                json!({
                    "start": "2026-01-01T00:00:00Z",
                    "end": "2026-01-01T01:00:00Z",
                    "interruptions": []
                }),
            );
            obj.insert("wallClockSeconds".to_string(), json!(wall));
            obj.insert("agentCount".to_string(), json!(3));
            obj.insert("tokenInput".to_string(), json!(100));
            obj.insert("tokenOutput".to_string(), json!(50));
            obj.insert("estimatedCostUsd".to_string(), json!(1.25));
            obj.insert("commits".to_string(), json!(2));
            obj.insert("reviewRounds".to_string(), json!(1));
            obj.insert("defectsIntroduced".to_string(), json!(0));
            obj.insert("defectsCaught".to_string(), json!(1));
            obj.insert("humanInterventions".to_string(), json!(0));
            if let Some(prov) = obj.get_mut("provenance").and_then(Value::as_object_mut) {
                for v in prov.values_mut() {
                    *v = json!("x");
                }
            }
            if let Some(evid) = obj.get_mut("evidence").and_then(Value::as_object_mut) {
                evid.insert("testOutcomes".to_string(), json!(["pass"]));
                evid.insert("paths".to_string(), json!(["p"]));
            }
            extra(val);
        });
    }

    fn complete_all(&self) {
        for w in WORKLOADS {
            for m in MODES {
                self.complete_record(&format!("{w}--{m}"), 100, |_| {});
            }
        }
    }

    fn rejects(&self, token: &str, field: &str) {
        let out_s = self.out_str();

        let val_out = self.run_bench(&["validate", &out_s]);
        assert_eq!(
            val_out.status, 1,
            "validate expected exit 1 for ({token:?}, {field:?}), got {}:\n{}",
            val_out.status, val_out.combined
        );
        assert!(
            val_out.stderr.contains(token),
            "validate stderr missing token {token:?}:\n{}",
            val_out.stderr
        );
        assert!(
            val_out.stderr.contains(field),
            "validate stderr missing field {field:?}:\n{}",
            val_out.stderr
        );

        let sum_out = self.run_bench(&["summarize", &out_s]);
        assert_eq!(
            sum_out.status, 1,
            "summarize expected exit 1 for ({token:?}, {field:?}), got {}:\n{}",
            sum_out.status, sum_out.combined
        );
        assert!(
            sum_out.stderr.contains(token),
            "summarize stderr missing token {token:?}:\n{}",
            sum_out.stderr
        );
        assert!(
            sum_out.stderr.contains(field),
            "summarize stderr missing field {field:?}:\n{}",
            sum_out.stderr
        );
        assert!(
            sum_out.stdout.is_empty(),
            "summarize stdout must be empty on rejection, got:\n{}",
            sum_out.stdout
        );
    }
}

fn read_json(path: &Path) -> Value {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()))
}

#[test]
fn init_creates_manifest_and_ten_distinct_templates_that_validate() {
    let h = BenchHarness::new();
    let out_s = h.out_str();

    let res = h.run_bench(&["init", &out_s]);
    assert_eq!(res.status, 0, "init failed:\n{}", res.combined);

    let manifest = read_json(&h.manifest_path());
    assert_eq!(
        manifest.get("schemaVersion").and_then(Value::as_str),
        Some("loom-workflow-benchmark/v1")
    );
    let records = manifest
        .get("records")
        .and_then(Value::as_array)
        .expect("manifest.records must be an array");
    assert_eq!(records.len(), 10);
    let distinct: HashSet<&str> = records.iter().filter_map(Value::as_str).collect();
    assert_eq!(distinct.len(), 10);

    let json_count = fs::read_dir(h.out.join("records"))
        .expect("records dir must exist")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .count();
    assert_eq!(json_count, 10);

    let doc_fix = read_json(&h.record_path("doc-fix--loom"));
    assert_eq!(
        doc_fix.get("status").and_then(Value::as_str),
        Some("incomplete")
    );
    assert_eq!(doc_fix.get("wallClockSeconds"), Some(&Value::Null));
    assert_eq!(
        doc_fix.get("timestamps").and_then(|t| t.get("start")),
        Some(&Value::Null)
    );
    assert_eq!(
        doc_fix
            .get("timestamps")
            .and_then(|t| t.get("interruptions")),
        Some(&json!([]))
    );

    let val = h.run_bench(&["validate", &out_s]);
    assert_eq!(val.status, 0, "validate failed:\n{}", val.combined);
}

#[test]
fn init_refuses_an_existing_directory_and_leaves_it_unchanged() {
    let h = BenchHarness::new();
    let out_s = h.out_str();

    fs::create_dir_all(&h.out).expect("mkdir out");
    common::write_file(&h.out.join("file"), "keep\n");

    let res = h.run_bench(&["init", &out_s]);
    assert_eq!(res.status, 1, "unexpected output:\n{}", res.combined);
    assert!(
        res.stderr.contains("exists"),
        "expected 'exists' on stderr:\n{}",
        res.stderr
    );
    assert_eq!(
        fs::read_to_string(h.out.join("file")).expect("read file"),
        "keep\n"
    );
    let entries: Vec<String> = fs::read_dir(&h.out)
        .expect("read_dir out")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["file".to_string()]);
}

#[test]
fn usage_errors_exit_2() {
    let h = BenchHarness::new();
    let cases: &[&[&str]] = &[
        &[],
        &["init"],
        &["bogus", "x"],
        &["validate", "a", "b"],
        &["summarize"],
    ];
    for args in cases {
        let res = h.run_bench(args);
        assert_eq!(
            res.status, 2,
            "args {args:?} expected exit 2, got {}:\n{}",
            res.status, res.combined
        );
        assert!(
            res.stderr.contains("usage"),
            "args {args:?} stderr missing 'usage':\n{}",
            res.stderr
        );
    }
}

#[test]
fn complete_dataset_validates_and_summarizes() {
    let h = BenchHarness::new();
    let out_s = h.out_str();
    h.init();
    h.complete_all();

    let val = h.run_bench(&["validate", &out_s]);
    assert_eq!(val.status, 0, "validate failed:\n{}", val.combined);

    let sum = h.run_bench(&["summarize", &out_s]);
    assert_eq!(sum.status, 0, "summarize failed:\n{}", sum.combined);
    assert!(
        sum.stdout
            .contains("wallClockSeconds: loom=100 single-agent=100 delta=0"),
        "unexpected summarize output:\n{}",
        sum.stdout
    );
}

#[test]
fn delta_is_loom_minus_single_agent_in_both_directions() {
    let h = BenchHarness::new();
    let out_s = h.out_str();
    h.init();
    h.complete_all();

    h.complete_record("feature--loom", 120, |_| {});
    h.complete_record("feature--single-agent", 90, |_| {});
    let sum = h.run_bench(&["summarize", &out_s]);
    assert_eq!(sum.status, 0, "summarize failed:\n{}", sum.combined);
    assert!(
        sum.stdout
            .contains("wallClockSeconds: loom=120 single-agent=90 delta=30"),
        "unexpected positive delta:\n{}",
        sum.stdout
    );

    h.complete_record("feature--loom", 90, |_| {});
    h.complete_record("feature--single-agent", 120, |_| {});
    let sum = h.run_bench(&["summarize", &out_s]);
    assert_eq!(sum.status, 0, "summarize failed:\n{}", sum.combined);
    assert!(
        sum.stdout
            .contains("wallClockSeconds: loom=90 single-agent=120 delta=-30"),
        "unexpected negative delta:\n{}",
        sum.stdout
    );
}

#[test]
fn incomplete_members_and_null_metrics_with_reasons_yield_unknown() {
    let h = BenchHarness::new();
    let out_s = h.out_str();
    h.init();
    h.complete_all();

    let val = h.run_bench(&["validate", &out_s]);
    assert_eq!(val.status, 0, "validate failed:\n{}", val.combined);

    h.complete_record("security--loom", 100, |v| {
        v["tokenInput"] = Value::Null;
        v["unknownReasons"] = json!({"tokenInput": "not exported"});
    });
    h.edit_record("doc-fix--single-agent", |v| {
        v["status"] = json!("incomplete");
        v["wallClockSeconds"] = json!(7);
    });

    let sum = h.run_bench(&["summarize", &out_s]);
    assert_eq!(sum.status, 0, "summarize failed:\n{}", sum.combined);
    assert!(
        sum.stdout
            .contains("tokenInput: loom=unknown single-agent=100 delta=unknown"),
        "unexpected tokenInput summary:\n{}",
        sum.stdout
    );
    assert!(
        sum.stdout
            .contains("tokenOutput: loom=50 single-agent=50 delta=0"),
        "unexpected tokenOutput summary:\n{}",
        sum.stdout
    );
    assert!(
        sum.stdout
            .contains("wallClockSeconds: loom=100 single-agent=7 delta=unknown"),
        "unexpected wallClockSeconds summary:\n{}",
        sum.stdout
    );
}

#[test]
fn missing_manifest_and_missing_record() {
    let h = BenchHarness::new();
    let out_s = h.out_str();

    let val = h.run_bench(&["validate", &out_s]);
    assert_eq!(val.status, 1, "unexpected output:\n{}", val.combined);
    assert!(
        val.stderr.contains("missing"),
        "expected 'missing' on stderr:\n{}",
        val.stderr
    );

    h.init();
    fs::remove_file(h.record_path("feature--loom")).expect("remove record");
    h.rejects("missing", "feature--loom");
}

#[test]
fn malformed_json_and_wrong_schema_or_keys() {
    let h = BenchHarness::new();
    h.init();
    common::write_file(&h.record_path("feature--loom"), "{\n");
    h.rejects("invalid", "feature--loom");

    fs::remove_dir_all(&h.out).expect("clean out");
    h.init();
    h.edit_record("feature--loom", |v| {
        v["extra"] = json!(1);
    });
    h.rejects("invalid", "feature--loom");

    h.edit_manifest(|v| {
        v["schemaVersion"] = json!("v0");
    });
    h.rejects("invalid", "manifest");
}

#[test]
fn duplicate_pair_names_the_pair() {
    let h = BenchHarness::new();
    h.init();
    h.edit_manifest(|v| {
        let first = v["records"][0].clone();
        v["records"][1] = first;
    });
    h.rejects("duplicate", "doc-fix--loom");
}

#[test]
fn negative_noninteger_and_bad_values_name_the_field() {
    let h = BenchHarness::new();
    h.init();
    h.complete_all();

    h.edit_record("feature--loom", |v| {
        v["wallClockSeconds"] = json!(-1);
    });
    h.rejects("invalid", "wallClockSeconds");

    h.complete_record("feature--loom", 100, |v| {
        v["commits"] = json!(1.5);
    });
    h.rejects("invalid", "commits");

    h.complete_record("feature--loom", 100, |v| {
        v["agentCount"] = json!("3");
    });
    h.rejects("invalid", "agentCount");

    h.complete_record("feature--loom", 100, |_| {});
    h.edit_record("feature--loom", |v| {
        v["workload"] = json!("other");
    });
    h.rejects("invalid", "workload");

    h.edit_record("feature--loom", |v| {
        v["workload"] = json!("feature");
        v["mode"] = json!("single-agent");
    });
    h.rejects("invalid", "mode");

    h.edit_record("feature--loom", |v| {
        v["mode"] = json!("loom");
        v["status"] = json!("done");
    });
    h.rejects("invalid", "status");
}

#[test]
fn invalid_and_reversed_timestamps() {
    let h = BenchHarness::new();
    h.init();
    h.complete_all();

    h.edit_record("feature--loom", |v| {
        v["timestamps"]["start"] = json!("yesterday");
    });
    h.rejects("invalid", "timestamps");

    h.complete_record("feature--loom", 100, |_| {});
    h.edit_record("feature--loom", |v| {
        v["timestamps"]["end"] = json!("2025-01-01T00:00:00Z");
    });
    h.rejects("invalid", "timestamps");

    h.complete_record("feature--loom", 100, |_| {});
    h.edit_record("feature--loom", |v| {
        v["timestamps"]["end"] = Value::Null;
    });
    h.rejects("invalid", "timestamps");
}

#[test]
fn impossible_calendar_dates_are_rejected() {
    let h = BenchHarness::new();
    h.init();
    h.complete_all();

    h.edit_record("feature--loom", |v| {
        v["timestamps"]["start"] = json!("2026-02-30T12:00:00Z");
    });
    h.rejects("invalid", "timestamps");

    h.complete_record("feature--loom", 100, |_| {});
    h.edit_record("feature--loom", |v| {
        v["timestamps"]["end"] = json!("2026-02-30T12:00:00Z");
    });
    h.rejects("invalid", "timestamps");
}

#[test]
fn missing_provenance_evidence_and_unknown_reason() {
    let h = BenchHarness::new();
    h.init();
    h.complete_all();

    h.edit_record("feature--loom", |v| {
        v["provenance"]["model"] = json!("");
    });
    h.rejects("provenance", "model");

    h.complete_record("feature--loom", 100, |_| {});
    h.edit_record("feature--loom", |v| {
        v["evidence"]["paths"] = json!([]);
    });
    h.rejects("evidence", "paths");

    h.complete_record("feature--loom", 100, |_| {});
    h.edit_record("feature--loom", |v| {
        v["evidence"]["testOutcomes"] = json!([]);
    });
    h.rejects("evidence", "testOutcomes");

    h.complete_record("feature--loom", 100, |_| {});
    h.edit_record("feature--loom", |v| {
        v["commits"] = Value::Null;
    });
    h.rejects("unknown reason", "commits");
}
