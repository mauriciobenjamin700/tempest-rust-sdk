//! Contract tests: the task messages, labels, cron matching, schedules,
//! results and helpers are byte-for-byte what Python's
//! `tempest_fastapi_sdk.tasks` (pinned v0.385.0, `TaskIQ` 0.12.6,
//! `pycron` 3.2.0) produces.
//!
//! `tests/fixtures/tasks.json` is recorded by
//! `scripts/python_tasks_fixtures.py`; nothing here needs a broker.

#![cfg(feature = "tasks")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::tasks::{
    CronOffsetEnum, ExceptionRepr, LabelType, LabelValue, Labels, Phase, PhasePlan, RetryPolicy,
    ScheduleEntry, ScheduleTracker, ScheduledTask, Task, TaskError, TaskOptions, TaskQueue,
    TaskQueueError, TaskiqMessage, TaskiqResult, daily, every_minute, every_n_minutes, hourly,
    is_cron_task_now, is_heartbeat_fresh, is_now, is_terminal_failure, monthly, next_runs,
    normalize_cron_offset, parse_label, prepare_label, read_heartbeat, validate_max_age, weekdays,
    weekends, weekly, write_heartbeat,
};

const FIXTURES: &str = include_str!("fixtures/tasks.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("an RFC 3339 instant")
        .with_timezone(&Utc)
}

fn iso(moment: &DateTime<Utc>) -> String {
    tempest_rust_sdk::schemas::format_utc(moment)
}

fn labels_from(value: &Value) -> Labels {
    value
        .as_object()
        .expect("an object")
        .iter()
        .map(|(name, value)| (name.clone(), LabelValue::from(value.clone())))
        .collect()
}

fn offset(value: &Value) -> Option<TimeDelta> {
    value
        .as_str()
        .map(|text| normalize_cron_offset(text).expect("a fixed offset"))
}

fn error_message(error: &TaskQueueError) -> String {
    match error {
        TaskQueueError::Value(message) => message.clone(),
        other => panic!("not a ValueError: {other}"),
    }
}

#[test]
fn labels_are_prepared_as_taskiq_sends_them() {
    let values: Vec<(&str, LabelValue)> = vec![
        ("int", LabelValue::Int(5)),
        ("negative", LabelValue::Int(-3)),
        ("str", LabelValue::from("queue-a")),
        ("empty", LabelValue::from("")),
        ("unicode", LabelValue::from("café")),
        ("float", LabelValue::Float(2.5)),
        ("whole_float", LabelValue::Float(30.0)),
        ("big_float", LabelValue::Float(1e16)),
        ("true", LabelValue::Bool(true)),
        ("false", LabelValue::Bool(false)),
        ("bytes", LabelValue::Bytes(b"\x00ab".to_vec())),
        ("none", LabelValue::Json(Value::Null)),
        ("list", LabelValue::Json(json!([1, "a"]))),
        ("dict", LabelValue::Json(json!({"a": 1}))),
    ];
    let cases: &Vec<Value> = FIXTURE["labels"]["prepare"].as_array().expect("cases");
    assert_eq!(cases.len(), values.len());
    for ((name, value), case) in values.iter().zip(cases) {
        assert_eq!(case["name"], *name);
        let (text, kind) = prepare_label(value);
        assert_eq!(
            json!({"name": name, "text": text, "type": kind.number()}),
            *case,
            "{name}"
        );
    }
}

#[test]
fn labels_are_parsed_as_the_worker_reads_them() {
    for case in FIXTURE["labels"]["parse"].as_array().expect("cases") {
        let kind: LabelType =
            LabelType::from_number(case["type"].as_i64().expect("a type")).expect("a known type");
        let parsed: Option<LabelValue> = parse_label(&case["text"], kind);
        match case.get("value") {
            None => assert_eq!(parsed, None, "{case}"),
            Some(expected) => {
                let value: LabelValue = parsed.expect("parsed");
                let rendered: Value = match &value {
                    LabelValue::Bytes(bytes) => json!({"bytes": bytes}),
                    other => other.to_json(),
                };
                assert_eq!(rendered, *expected, "{case}");
            }
        }
    }
}

fn registered(name: &str) -> Task {
    let fresh: TaskQueue = TaskQueue::memory();
    let body = |_call| async { Ok(Value::Null) };
    let task: Result<Task, TaskQueueError> = match name {
        "emails:send" => fresh.task(TaskOptions::new(name), body),
        "reports:nightly" => fresh.task(
            TaskOptions::new(name)
                .retry(RetryPolicy {
                    max_retries: 5,
                    ..RetryPolicy::default()
                })
                .timeout(2.5),
            body,
        ),
        "ack:received" => fresh.task(
            TaskOptions::new(name)
                .label("ack_type", "when_received")
                .label("priority", 3)
                .label("queue_name", "fast"),
            body,
        ),
        "sweep:cron" => fresh.cron(
            "*/5 * * * *",
            Some(CronOffsetEnum::Brasilia.offset()),
            TaskOptions::new(name),
            body,
        ),
        "digest:cron" => fresh.cron("0 9 * * MON-FRI", None, TaskOptions::new(name), body),
        "poll:interval" => fresh.interval(TimeDelta::seconds(30), TaskOptions::new(name), body),
        "poll:long" => fresh.interval(
            TimeDelta::minutes(90) + TimeDelta::milliseconds(500),
            TaskOptions::new(name),
            body,
        ),
        "india:cron" => fresh.cron(
            "0 0 * * *",
            Some(TimeDelta::hours(5) + TimeDelta::minutes(30)),
            TaskOptions::new(name),
            body,
        ),
        other => panic!("no task {other}"),
    };
    task.expect("registered")
}

#[test]
fn a_call_is_the_message_taskiq_sends() {
    let queue: TaskQueue = TaskQueue::memory();
    let cases: &Vec<Value> = FIXTURE["messages"].as_array().expect("cases");
    assert_eq!(cases.len(), 24);
    for (index, case) in cases.iter().enumerate() {
        let name: &str = case["task_name"].as_str().expect("a name");
        let args: Vec<Value> = case["args"].as_array().expect("args").clone();
        let kwargs: Map<String, Value> = case["kwargs"].as_object().expect("kwargs").clone();
        let mut message: TaskiqMessage = if case["by_name"] == true {
            queue.message_by_name(name, args, kwargs)
        } else {
            registered(name).message(args, kwargs)
        };
        message.task_id = format!("{:032x}", index / 2);
        assert_eq!(
            String::from_utf8(message.encode()).expect("UTF-8"),
            case["body"].as_str().expect("a body"),
            "{name} by_name={}",
            case["by_name"]
        );
        let texts: Value = Value::Object(
            message
                .label_texts()
                .into_iter()
                .map(|(name, text)| (name, Value::String(text)))
                .collect(),
        );
        assert_eq!(texts, case["labels"], "{name}");
    }
}

#[test]
fn task_ids_come_from_the_generator() {
    let queue: TaskQueue = TaskQueue::memory();
    let counter: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(7));
    queue.with_id_generator(Arc::new(move || {
        format!("{:032x}", counter.fetch_add(1, Ordering::SeqCst))
    }));
    let first: TaskiqMessage = queue.message_by_name("t", Vec::new(), Map::new());
    let second: TaskiqMessage = queue.message_by_name("t", Vec::new(), Map::new());
    assert_eq!(first.task_id, format!("{:032x}", 7));
    assert_eq!(second.task_id, format!("{:032x}", 8));
    let random: TaskiqMessage = TaskQueue::memory().message_by_name("t", Vec::new(), Map::new());
    assert_eq!(random.task_id.len(), 32);
}

#[test]
fn a_body_decodes_as_the_worker_reads_it() {
    for case in FIXTURE["decode"].as_array().expect("cases") {
        let body: &str = case["body"].as_str().expect("a body");
        let decoded: Option<TaskiqMessage> = TaskiqMessage::decode(body.as_bytes());
        if case["skipped"] == true {
            assert_eq!(decoded, None, "{body}");
            continue;
        }
        let message: TaskiqMessage = decoded.expect("decoded");
        let labels: Map<String, Value> = message
            .labels
            .iter()
            .map(|(name, value)| {
                let rendered: Value = match value {
                    LabelValue::Bytes(bytes) => json!({"bytes": bytes}),
                    other => other.to_json(),
                };
                (name.clone(), rendered)
            })
            .collect();
        assert_eq!(
            json!({
                "body": body,
                "skipped": false,
                "task_id": message.task_id,
                "task_name": message.task_name,
                "labels": labels,
                "args": message.args,
                "kwargs": message.kwargs,
            }),
            *case
        );
    }
}

fn int_arg(args: &[Value], index: usize, default: i64) -> i64 {
    args.get(index).and_then(Value::as_i64).unwrap_or(default)
}

#[test]
fn cron_builders_write_pythons_expressions() {
    for case in FIXTURE["cron"]["builders"].as_array().expect("cases") {
        let args: &Vec<Value> = case["args"].as_array().expect("args");
        let built: Result<String, TaskQueueError> =
            match case["builder"].as_str().expect("a builder") {
                "every_minute" => Ok(every_minute()),
                "every_n_minutes" => every_n_minutes(int_arg(args, 0, 0)),
                "hourly" => hourly(int_arg(args, 0, 0)),
                "daily" => daily(int_arg(args, 0, 0), int_arg(args, 1, 0)),
                "weekly" => weekly(
                    args[0].as_str().expect("a day"),
                    int_arg(args, 1, 0),
                    int_arg(args, 2, 0),
                ),
                "weekdays" => weekdays(int_arg(args, 0, 0), int_arg(args, 1, 0)),
                "weekends" => weekends(int_arg(args, 0, 0), int_arg(args, 1, 0)),
                "monthly" => monthly(
                    int_arg(args, 0, 1),
                    int_arg(args, 1, 0),
                    int_arg(args, 2, 0),
                ),
                other => panic!("no builder {other}"),
            };
        match (built, case.get("value")) {
            (Ok(value), Some(expected)) => assert_eq!(value, *expected, "{case}"),
            (Err(error), None) => assert_eq!(error_message(&error), case["error"], "{case}"),
            (outcome, _) => panic!("{case}: {outcome:?}"),
        }
    }
}

#[test]
fn cron_offsets_normalize_as_python_except_time_zone_keys() {
    for case in FIXTURE["cron"]["offsets"].as_array().expect("cases") {
        let text: &str = case["offset"].as_str().expect("an offset");
        let normalized: Result<TimeDelta, TaskQueueError> = normalize_cron_offset(text);
        if let Some(seconds) = case.get("seconds") {
            let delta: TimeDelta = normalized.expect("a fixed offset");
            #[expect(clippy::cast_precision_loss, reason = "whole seconds of an offset")]
            let got: f64 = delta.num_seconds() as f64;
            assert_eq!(json!(got), *seconds, "{text}");
        } else if let Some(error) = case.get("error") {
            assert_eq!(
                error_message(&normalized.expect_err("refused")),
                *error,
                "{text}"
            );
        } else {
            let refused: String = error_message(&normalized.expect_err("D11: no tz database"));
            assert!(
                refused.starts_with(&format!("cron_offset '{text}' is neither")),
                "{refused}"
            );
        }
    }
}

#[test]
fn cron_offset_enum_values_are_pythons() {
    assert_eq!(CronOffsetEnum::Brasilia.value(), "-03:00");
    assert_eq!(CronOffsetEnum::Brasilia.offset(), TimeDelta::hours(-3));
}

#[test]
fn pycron_matches_the_same_minutes() {
    let cases: &Vec<Value> = FIXTURE["cron"]["is_now"].as_array().expect("cases");
    assert_eq!(cases.len(), 391);
    for case in cases {
        let matched: bool = is_now(
            case["cron"].as_str().expect("a cron"),
            &instant(case["at"].as_str().expect("an instant")),
        )
        .expect("a valid expression");
        assert_eq!(json!(matched), case["matches"], "{case}");
    }
}

#[test]
fn broken_expressions_are_refused_and_zero_steps_too() {
    for case in FIXTURE["cron"]["broken"].as_array().expect("cases") {
        let expression: &str = case["cron"].as_str().expect("a cron");
        let error = is_now(expression, &instant("2026-01-01T00:00:00Z")).expect_err("refused");
        assert_eq!(error.expression(), expression);
    }
}

#[test]
fn a_cron_task_is_due_as_taskiq_decides() {
    for case in FIXTURE["cron"]["task_now"].as_array().expect("cases") {
        let last: Option<DateTime<Utc>> = case["last_run"].as_str().map(instant);
        let ready: bool = is_cron_task_now(
            case["cron"].as_str().expect("a cron"),
            &instant(case["now"].as_str().expect("now")),
            offset(&case["offset"]),
            last.as_ref(),
        )
        .expect("valid");
        assert_eq!(json!(ready), case["ready"], "{case}");
    }
}

#[test]
fn next_runs_follow_a_frozen_clock() {
    for case in FIXTURE["cron"]["next_runs"].as_array().expect("cases") {
        let runs: Vec<String> = next_runs(
            case["cron"].as_str().expect("a cron"),
            offset(&case["offset"]),
            &instant("2026-01-01T00:00:30Z"),
            5,
            TimeDelta::days(1500),
        )
        .expect("valid")
        .iter()
        .map(iso)
        .collect();
        assert_eq!(json!(runs), case["runs"], "{case}");
    }
}

#[test]
fn normalized_schedules_hold_the_same_offsets() {
    for case in FIXTURE["cron"]["normalize_schedule"]
        .as_array()
        .expect("cases")
    {
        for (spec, result) in case["spec"]
            .as_array()
            .expect("spec")
            .iter()
            .zip(case["result"].as_array().expect("result"))
        {
            if let Some(text) = spec.get("cron_offset").and_then(Value::as_str) {
                let delta: TimeDelta = normalize_cron_offset(text).expect("fixed");
                #[expect(clippy::cast_precision_loss, reason = "whole seconds of an offset")]
                let seconds: f64 = delta.num_seconds() as f64;
                assert_eq!(json!(seconds), result["cron_offset"]);
            }
        }
    }
}

#[test]
fn the_scheduler_loop_sends_on_the_same_ticks() {
    let task = |id: &str| ScheduledTask {
        task_name: "t".to_owned(),
        labels: Labels::new(),
        schedule_id: id.to_owned(),
        args: Vec::new(),
        kwargs: Map::new(),
        cron: None,
        cron_offset: None,
        interval: None,
        time: None,
        task_id: None,
    };
    let tasks: Vec<ScheduledTask> = vec![
        ScheduledTask {
            cron: Some("* * * * *".to_owned()),
            ..task("every-minute")
        },
        ScheduledTask {
            cron: Some("*/2 * * * *".to_owned()),
            ..task("every-2")
        },
        ScheduledTask {
            cron: Some("1 21 * * *".to_owned()),
            cron_offset: Some(TimeDelta::hours(-3)),
            ..task("offset")
        },
        ScheduledTask {
            interval: Some(TimeDelta::seconds(30)),
            ..task("interval-30")
        },
        ScheduledTask {
            interval: Some(TimeDelta::seconds(45)),
            ..task("interval-td")
        },
        ScheduledTask {
            time: Some(instant("2026-01-01T00:01:30Z")),
            ..task("at-time")
        },
        ScheduledTask {
            cron: Some("3 * * * *".to_owned()),
            interval: Some(TimeDelta::seconds(100)),
            ..task("cron-and-interval")
        },
    ];
    let mut tracker: ScheduleTracker = ScheduleTracker::new();
    let start: DateTime<Utc> = instant("2026-01-01T00:00:58.4Z");
    let mut ticks: Vec<Value> = Vec::new();
    for second in 0..200 {
        let now: DateTime<Utc> = start + TimeDelta::seconds(second);
        let sent: Vec<&str> = tasks
            .iter()
            .filter(|task| tracker.is_ready(task, &now))
            .map(|task| task.schedule_id.as_str())
            .collect();
        if !sent.is_empty() {
            ticks.push(json!({"now": iso(&now), "sent": sent}));
        }
    }
    assert_eq!(Value::Array(ticks), FIXTURE["scheduler"]);
}

fn exception(exc_type: &str, module: &str, args: Vec<Value>) -> TaskError {
    TaskError::new(exc_type, module, args)
}

#[test]
fn results_are_stored_as_taskiq_stores_them() {
    let cases: Vec<(&str, Value, Option<TaskError>, f64, Value)> = vec![
        ("none", Value::Null, None, 0.0, json!({})),
        (
            "int",
            json!(42),
            None,
            0.12,
            json!({"retry_on_error": true, "max_retries": 5}),
        ),
        (
            "unicode",
            json!({"name": "José", "emoji": "🎉", "list": [1, 2.5, null]}),
            None,
            1.5,
            json!({"queue_name": "fast"}),
        ),
        (
            "value_error",
            Value::Null,
            Some(TaskError::value_error("boom")),
            0.01,
            json!({}),
        ),
        (
            "args",
            Value::Null,
            Some(exception(
                "ValueError",
                "builtins",
                vec![json!(1), json!("x"), Value::Null],
            )),
            0.0,
            json!({}),
        ),
        (
            "timeout",
            Value::Null,
            Some(TaskError::timeout()),
            2.5,
            json!({"timeout": 2.5}),
        ),
        (
            "custom",
            Value::Null,
            Some(exception(
                "PaymentError",
                "app.errors",
                vec![json!("card declined")],
            )),
            0.3,
            json!({}),
        ),
        (
            "unicode_error",
            Value::Null,
            Some(TaskError::runtime_error("não")),
            0.0,
            json!({}),
        ),
        (
            "no_result",
            Value::Null,
            Some(TaskError::no_result()),
            0.0,
            json!({}),
        ),
    ];
    let recorded: &Vec<Value> = FIXTURE["results"].as_array().expect("cases");
    assert_eq!(recorded.len(), cases.len());
    for ((name, value, error, seconds, labels), case) in cases.into_iter().zip(recorded) {
        assert_eq!(case["case"], name);
        let result: TaskiqResult = TaskiqResult {
            is_err: error.is_some(),
            log: None,
            return_value: value,
            execution_time: seconds,
            labels: labels.as_object().expect("labels").clone(),
            error: error.map(|error| error.repr().clone()),
        };
        let stored: &str = case["stored"].as_str().expect("stored");
        assert_eq!(result.encode(), stored, "{name}");
        assert_eq!(
            TaskiqResult::decode(stored.as_bytes()).expect("decoded"),
            result
        );
    }
}

#[test]
fn a_stored_exception_reads_back() {
    let stored: &Value = &FIXTURE["results"][5]["stored"];
    let result: TaskiqResult =
        TaskiqResult::decode(stored.as_str().expect("stored").as_bytes()).expect("decoded");
    let error: ExceptionRepr = result.error.expect("an error");
    assert_eq!(error.exc_type, "TimeoutError");
    assert_eq!(TaskError::from(error), TaskError::timeout());
}

#[test]
fn retry_policies_and_terminal_failures_match() {
    for case in FIXTURE["retry"]["policies"].as_array().expect("cases") {
        let policy: RetryPolicy = RetryPolicy {
            max_retries: case["max_retries"].as_i64().expect("max"),
            on_error: case["on_error"].as_bool().expect("flag"),
        };
        let labels: Value = Value::Object(
            policy
                .as_labels()
                .iter()
                .map(|(name, value)| (name.clone(), value.to_json()))
                .collect(),
        );
        assert_eq!(labels, case["labels"]);
    }
    for case in FIXTURE["retry"]["terminal"].as_array().expect("cases") {
        let terminal: bool = is_terminal_failure(
            &labels_from(&case["labels"]),
            case["default_max_retries"].as_i64().expect("default"),
        );
        assert_eq!(json!(terminal), case["terminal"], "{case}");
    }
}

fn plan() -> PhasePlan {
    PhasePlan::new(
        vec![
            Phase::new("pdf", 0.3).seconds(0.5),
            Phase::new("table", 30.0)
                .seconds(18.0)
                .seconds_per_kilochar(0.3),
            Phase::new("reading", 20.0)
                .seconds(20.0)
                .seconds_per_kilochar(0.2),
            Phase::new("save", 1.0),
        ],
        0.95,
    )
    .expect("a plan")
}

#[test]
fn progress_plans_compute_the_same_fractions() {
    let progress: &Value = &FIXTURE["progress"];
    let plan: PhasePlan = plan();
    assert_eq!(json!(plan.names()), progress["names"]);
    for name in plan.names() {
        let (floor, ceiling) = plan.bounds(name).expect("known");
        assert_eq!(json!([floor, ceiling]), progress["bounds"][name]);
    }
    for case in progress["expected"].as_array().expect("cases") {
        let seconds: Option<f64> = plan.expected(
            case["phase"].as_str().expect("phase"),
            case["size"].as_f64(),
        );
        assert_eq!(json!(seconds), case["seconds"], "{case}");
    }
    for case in progress["fractions"].as_array().expect("cases") {
        let fraction: Option<f64> = plan.fraction(
            case["phase"].as_str().expect("phase"),
            case["elapsed"].as_f64().expect("elapsed"),
            case["size"].as_f64(),
            case["done"].as_f64(),
        );
        assert_eq!(json!(fraction), case["fraction"], "{case}");
    }
    for case in progress["refused"].as_array().expect("cases") {
        let phases: Vec<Phase> = case["phases"]
            .as_array()
            .expect("phases")
            .iter()
            .map(|pair| {
                Phase::new(
                    pair[0].as_str().expect("name"),
                    pair[1].as_f64().expect("weight"),
                )
            })
            .collect();
        let error = PhasePlan::new(phases, case["ceiling_margin"].as_f64().expect("margin"))
            .expect_err("refused");
        assert_eq!(error_message(&error), case["error"]);
    }
    let seconds: PhasePlan =
        PhasePlan::from_seconds(&[("a", 2.0), ("b", 6.0)], &[("b", 0.5)], 0.8).expect("a plan");
    assert_eq!(
        json!(seconds.bounds("a").map(|(a, b)| [a, b])),
        progress["from_seconds"]["bounds"]["a"]
    );
    assert_eq!(
        json!(seconds.bounds("b").map(|(a, b)| [a, b])),
        progress["from_seconds"]["bounds"]["b"]
    );
    let fraction: Option<f64> = seconds.fraction("b", 4.0, Some(2000.0), None);
    assert_eq!(json!(fraction), progress["from_seconds"]["fraction"]);
}

fn scratch(label: &str) -> std::path::PathBuf {
    let directory: std::path::PathBuf = std::env::temp_dir().join(format!(
        "trs-tasks-{label}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&directory).expect("a scratch directory");
    directory
}

#[test]
fn heartbeat_files_are_pythons() {
    let heartbeat: &Value = &FIXTURE["heartbeat"];
    let now: DateTime<Utc> = instant(heartbeat["now"].as_str().expect("now"));
    let directory: std::path::PathBuf = scratch("heartbeat");
    let path: std::path::PathBuf = directory.join("beat");
    for case in heartbeat["written"].as_array().expect("cases") {
        write_heartbeat(&path, Some(instant(case["now"].as_str().expect("now")))).expect("written");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            case["payload"].as_str().expect("payload")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode: u32 = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(format!("0o{mode:o}"), case["mode"].as_str().expect("mode"));
        }
    }
    for case in heartbeat["reads"].as_array().expect("cases") {
        std::fs::write(&path, case["text"].as_str().expect("text")).expect("written");
        let read: Option<String> = read_heartbeat(&path).map(|moment| iso(&moment));
        assert_eq!(json!(read), case["read"], "{case}");
    }
    for case in heartbeat["fresh"].as_array().expect("cases") {
        std::fs::write(&path, case["text"].as_str().expect("text")).expect("written");
        let fresh: bool =
            is_heartbeat_fresh(&path, case["max_age"].as_f64().expect("max_age"), Some(now))
                .expect("valid");
        assert_eq!(json!(fresh), case["fresh"], "{case}");
    }
    let missing: bool =
        is_heartbeat_fresh(&directory.join("missing"), 90.0, Some(now)).expect("valid");
    assert_eq!(json!(missing), heartbeat["missing"]);
    for case in heartbeat["refused"].as_array().expect("cases") {
        let max_age: f64 = case["max_age"]
            .as_str()
            .expect("text")
            .parse()
            .expect("a float");
        assert_eq!(
            error_message(&validate_max_age(max_age).expect_err("refused")),
            case["error"]
        );
    }
    std::fs::remove_dir_all(&directory).expect("cleaned");
}

#[test]
fn heartbeat_period_must_be_whole_seconds() {
    let queue: TaskQueue = TaskQueue::memory();
    let refused = queue
        .enable_heartbeat(Some("beat".into()), None, TimeDelta::milliseconds(1500))
        .expect_err("refused");
    assert_eq!(
        error_message(&refused),
        "enable_heartbeat(every=...) must be a whole number of seconds of at least 1, got 1.5s"
    );
    let none = queue
        .enable_heartbeat(None, None, TimeDelta::seconds(30))
        .expect_err("refused");
    assert_eq!(
        error_message(&none),
        "enable_heartbeat() needs worker_file, scheduler_file or both"
    );
    queue
        .enable_heartbeat(Some("beat".into()), None, TimeDelta::seconds(30))
        .expect("enabled");
    let twice = queue
        .enable_heartbeat(Some("beat".into()), None, TimeDelta::seconds(30))
        .expect_err("refused");
    assert!(matches!(twice, TaskQueueError::Runtime(_)));
}

#[test]
fn schedule_entries_repr_like_python() {
    let entry: ScheduleEntry = ScheduleEntry::cron("*/5 * * * *").with_offset(TimeDelta::hours(-3));
    assert_eq!(
        entry.python_repr(),
        "{'cron': '*/5 * * * *', 'cron_offset': datetime.timedelta(days=-1, seconds=75600)}"
    );
}
