//! Microbenchmark for Kanbrix's native `InMemoryCache` (`RwLock<HashMap>`).
//!
//! Evaluates single-threaded latency, multi-threaded lock contention across
//! read-heavy (95/5), balanced (50/50), and write-heavy (10/90) workloads,
//! and estimated memory usage.
//!
//! Run with:
//!   cargo run --release --example cache_benchmark

use kanbrix_api::common::cache::InMemoryCache;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

fn run_workload(
    label: &str,
    threads: usize,
    ops_per_thread: usize,
    read_percent: usize,
    key_space: usize,
) {
    let cache = Arc::new(InMemoryCache::with_config(key_space * 2, None));
    let payload = "x".repeat(256);
    for i in 0..key_space {
        cache.set(format!("kanbrix:v1:project:{i}"), payload.clone());
    }

    let start = Instant::now();
    thread::scope(|scope| {
        for t in 0..threads {
            let cache = Arc::clone(&cache);
            let payload = payload.clone();
            scope.spawn(move || {
                let mut hits = 0usize;
                for i in 0..ops_per_thread {
                    let key_idx = (i * 31 + t * 17) % key_space;
                    let key = format!("kanbrix:v1:project:{key_idx}");
                    if (i % 100) < read_percent {
                        if cache.get(&key).is_some() {
                            hits += 1;
                        }
                    } else {
                        cache.set(key, payload.clone());
                    }
                }
                std::hint::black_box(hits);
            });
        }
    });
    let elapsed = start.elapsed();
    let total_ops = threads * ops_per_thread;
    let ops_per_sec = total_ops as f64 / elapsed.as_secs_f64();
    let avg_ns = elapsed.as_nanos() as f64 / total_ops as f64;
    let mem_kb = cache.estimated_memory_bytes() as f64 / 1024.0;
    println!(
        "{label:<22} | threads={threads:<2} | total_ops={total_ops:<8} | {ops_per_sec:>12.0} ops/s | avg={avg_ns:>7.1} ns/op | mem={mem_kb:>7.1} KiB"
    );
}

fn main() {
    let divider = "-".repeat(100);
    println!("Kanbrix InMemoryCache (std::sync::RwLock<HashMap>) Benchmark");
    println!("{divider}");
    for threads in [1, 2, 4, 8] {
        run_workload("read-heavy (95/5)", threads, 100_000, 95, 1_024);
    }
    println!("{divider}");
    for threads in [1, 2, 4, 8] {
        run_workload("balanced (50/50)", threads, 50_000, 50, 1_024);
    }
    println!("{divider}");
    for threads in [1, 2, 4, 8] {
        run_workload("write-heavy (10/90)", threads, 50_000, 10, 1_024);
    }
}
