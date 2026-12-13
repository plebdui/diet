// Runs a batch of tool calls. Read-only batches run in parallel (max 4 workers); any
// batch with a mutating call runs serially. Results come back in the original call order.
use serde_json::Value;
use std::sync::Mutex;

pub const MAX_WORKERS: usize = 4;

pub fn is_read_only(name: &str) -> bool {
    matches!(name, "read_file" | "list_dir" | "memory_read" | "memory_search" | "memory_list")
}

pub fn run_batch<F>(calls: &[(String, Value)], run: F) -> Vec<String>
where
    F: Fn(&str, &Value) -> String + Sync,
{
    let parallel = calls.len() > 1 && calls.iter().all(|(n, _)| is_read_only(n));
    if !parallel {
        return calls.iter().map(|(n, a)| run(n, a)).collect();
    }
    let results: Vec<Mutex<String>> = calls.iter().map(|_| Mutex::new(String::new())).collect();
    let next = Mutex::new(0usize);
    std::thread::scope(|s| {
        for _ in 0..MAX_WORKERS.min(calls.len()) {
            s.spawn(|| loop {
                let i = {
                    let mut n = next.lock().unwrap();
                    let i = *n;
                    *n += 1;
                    i
                };
                if i >= calls.len() {
                    break;
                }
                let (name, args) = &calls[i];
                *results[i].lock().unwrap() = run(name, args);
            });
        }
    });
    results.into_iter().map(|m| m.into_inner().unwrap()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    #[test]
    fn four_reads_run_in_parallel() {
        let calls: Vec<(String, Value)> = (0..4).map(|i| ("read_file".to_string(), json!({"i": i}))).collect();
        let t0 = Instant::now();
        let out = run_batch(&calls, |_, a| {
            std::thread::sleep(Duration::from_millis(150));
            a["i"].to_string()
        });
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_millis(450), "took {elapsed:?}, expected ~150ms");
        assert_eq!(out, vec!["0", "1", "2", "3"]);
    }

    #[test]
    fn mutating_call_forces_serial_and_keeps_order() {
        let calls = vec![
            ("read_file".to_string(), json!({"i": 0})),
            ("write_file".to_string(), json!({"i": 1})),
            ("read_file".to_string(), json!({"i": 2})),
        ];
        let out = run_batch(&calls, |n, a| format!("{n}:{}", a["i"]));
        assert_eq!(out, vec!["read_file:0", "write_file:1", "read_file:2"]);
    }

    #[test]
    fn single_call_runs_inline() {
        let calls = vec![("bash".to_string(), json!({"cmd": "x"}))];
        assert_eq!(run_batch(&calls, |_, _| "done".to_string()), vec!["done"]);
    }
}
