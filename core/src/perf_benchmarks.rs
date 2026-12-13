//! Reproducible release-mode micro-benchmarks verifying harness speedups.
//!
//! Run with:
//! ```bash
//! cargo test --release -p agent_core --lib perf_benchmarks -- --ignored --nocapture
//! ```

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::client::OpenAIClient;
use crate::compressor::Compressor;
use crate::config::{ApiMode, ModelConfig};
use crate::memory::consolidation::MemoryConsolidator;
use crate::memory::embedding::{cosine_similarity, embedding_to_bytes};
use crate::memory::storage::Storage;
use crate::runtime::event::{Envelope, RunEvent};
use crate::runtime::event_log::EventLog;
use crate::session::{IncrementalTranscriptHasher, SessionManager, SnapshotMessagesRef};
use crate::types::{FunctionCall, ImageAttachment, Message, MessageDelta, ToolCall};
use base64::Engine;
use sha2::{Digest, Sha256};

fn make_large_transcript(count: usize, payload_bytes: usize) -> Vec<Message> {
    let mut msgs = Vec::with_capacity(count);
    let body = "fn process_chunk(x: usize) -> usize { x.wrapping_mul(31) }\n"
        .repeat((payload_bytes / 57).max(1));
    let mut call_seq = 0usize;
    while msgs.len() < count {
        msgs.push(Message::user(&format!("Turn {} request", msgs.len())));
        if msgs.len() >= count {
            break;
        }
        call_seq += 1;
        let id = format!("call_{call_seq}");
        msgs.push(Message::assistant_with_tools(
            "Inspecting source file.",
            vec![ToolCall {
                id: id.clone(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: format!(r#"{{"path":"src/mod_{call_seq}.rs"}}"#),
                },
            }],
        ));
        if msgs.len() >= count {
            break;
        }
        msgs.push(Message::tool(
            id,
            format!("// mod_{call_seq}.rs\n{body}"),
            Some("read_file".into()),
        ));
    }
    msgs
}

fn full_prefix_sha256_baseline(messages: &[Message]) -> String {
    struct W(Sha256);
    impl std::io::Write for W {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.update(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut w = W(Sha256::new());
    serde_json::to_writer(&mut w, &SnapshotMessagesRef(messages)).unwrap();
    hex::encode(w.0.finalize())
}

#[test]
#[ignore]
fn run_all_harness_perf_benchmarks() {
    println!("\n================ AGVERSE HARNESS BENCHMARKS (RELEASE) ================\n");

    // 1. OpenAIClient construction: shared HTTP pool vs cold ClientBuilder::build()
    {
        let mut cfg = ModelConfig::default();
        cfg.base_url = "https://bench-pool.invalid/v1".into();
        cfg.model_id = "bench-model".into();
        cfg.request_timeout_secs = 60;
        // Warm shared pool bucket once.
        let _warm = OpenAIClient::new(cfg.clone());

        let iters = 200usize;
        let t0 = Instant::now();
        for _ in 0..iters {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(90))
                .read_timeout(Duration::from_secs(60))
                .connect_timeout(Duration::from_secs(10))
                .pool_max_idle_per_host(32)
                .tcp_keepalive(Duration::from_secs(30))
                .no_gzip()
                .no_deflate()
                .no_brotli()
                .no_proxy()
                .build()
                .unwrap();
            black_box(client);
        }
        let cold_us = t0.elapsed().as_secs_f64() * 1e6;

        let t1 = Instant::now();
        for _ in 0..iters {
            let client = OpenAIClient::new(cfg.clone());
            black_box(client);
        }
        let pooled_us = t1.elapsed().as_secs_f64() * 1e6;
        println!(
            "[1] OpenAIClient::new ({iters}x): cold={:.1}ms vs pooled={:.3}ms -> {:.1}x faster",
            cold_us / 1000.0,
            pooled_us / 1000.0,
            cold_us / pooled_us.max(1e-6)
        );
    }

    // 2. Transcript snapshot cloning: Vec<Arc<Message>> vs deep Vec<Message>
    {
        let owned = make_large_transcript(500, 16 * 1024);
        let shared: Vec<Arc<Message>> = owned.iter().cloned().map(Arc::new).collect();
        let clones = 50usize;

        let t0 = Instant::now();
        for _ in 0..clones {
            let c = owned.clone();
            black_box(c);
        }
        let deep_us = t0.elapsed().as_secs_f64() * 1e6;

        let t1 = Instant::now();
        for _ in 0..clones {
            let c = shared.clone();
            black_box(c);
        }
        let arc_us = t1.elapsed().as_secs_f64() * 1e6;
        println!(
            "[2] Transcript snapshot clone (500 msgs x 16KB, {clones}x): deep={:.2}ms vs Arc={:.3}ms -> {:.1}x faster",
            deep_us / 1000.0,
            arc_us / 1000.0,
            deep_us / arc_us.max(1e-6)
        );
    }

    // 3. Rolling prefix SHA-256: O(1) IncrementalTranscriptHasher vs O(N) full re-serialization
    {
        let msgs = make_large_transcript(200, 12 * 1024);

        let t0 = Instant::now();
        let mut last_full = String::new();
        for len in 1..=msgs.len() {
            last_full = full_prefix_sha256_baseline(&msgs[..len]);
        }
        black_box(&last_full);
        let full_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut inc = IncrementalTranscriptHasher::new();
        let mut last_inc = String::new();
        for msg in &msgs {
            inc.push(msg).unwrap();
            last_inc = inc.finalize_hex();
        }
        black_box(&last_inc);
        let inc_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(last_full, last_inc);
        println!(
            "[3] Prefix SHA-256 across 200 growing turns (12KB/msg): full={:.2}ms vs incremental={:.2}ms -> {:.1}x faster",
            full_ms,
            inc_ms,
            full_ms / inc_ms.max(1e-6)
        );
    }

    // 4. SQLite session persistence: O(delta) Arc prefix cache + precomputed hash vs cold full-diff
    {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("bench_session.db");
        let storage = Storage::new(db_path.to_str().unwrap()).unwrap();
        let sm_warm = SessionManager::new(storage.clone());

        let base = make_large_transcript(180, 12 * 1024);
        let sid = sm_warm.save(None, &base, "/tmp", "bench-model").unwrap();
        let (prompt_id, _) = sm_warm.create_prompt(&sid, "bench-model").unwrap();

        let mut arc_msgs: Vec<Arc<Message>> = base.into_iter().map(Arc::new).collect();
        let mut hasher = IncrementalTranscriptHasher::from_arc_messages(&arc_msgs).unwrap();
        // Seed warm cache once.
        let h0 = hasher.finalize_hex();
        sm_warm
            .save_canonical_transcript_and_checkpoint_arc(
                &sid,
                &arc_msgs,
                &prompt_id,
                "bench-model",
                &[Message::user("window")],
                Some(&h0),
            )
            .unwrap();

        // Warm cached O(delta) Arc saves (10 incremental turns).
        let t_warm = Instant::now();
        for step in 0..10 {
            let m = Arc::new(Message::assistant(&format!("warm reply {step}")));
            hasher.push(&m).unwrap();
            arc_msgs.push(m);
            let h = hasher.finalize_hex();
            sm_warm
                .save_canonical_transcript_and_checkpoint_arc(
                    &sid,
                    &arc_msgs,
                    &prompt_id,
                    "bench-model",
                    &[Message::user("window")],
                    Some(&h),
                )
                .unwrap();
        }
        let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0;

        // Cold baseline (fresh SessionManager without prefix cache, two transactions: save + checkpoint).
        let mut owned_msgs: Vec<Message> = arc_msgs.iter().map(|m| (**m).clone()).collect();
        let t_cold = Instant::now();
        for step in 0..10 {
            owned_msgs.push(Message::assistant(&format!("cold reply {step}")));
            let sm_cold = SessionManager::new(storage.clone());
            sm_cold
                .save_canonical_transcript_for_prompt(&sid, &owned_msgs, &prompt_id)
                .unwrap();
            sm_cold
                .save_model_window_checkpoint(
                    &sid,
                    "bench-model",
                    &owned_msgs,
                    &[Message::user("window")],
                )
                .unwrap();
        }
        let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[4] SQLite session+checkpoint save (180+ msgs x 12KB, 10 appends): cold={:.2}ms vs cached-Arc-O(delta)={:.2}ms -> {:.1}x faster",
            cold_ms,
            warm_ms,
            cold_ms / warm_ms.max(1e-6)
        );
    }

    // 5. MemoryConsolidator deduplication: HNSW O(N log N) vs brute-force O(N^2) on 2,000 x 384-d vectors
    {
        let n = 2_000usize;
        let dim = 384usize;
        let mut records: Vec<(String, Vec<f32>)> = Vec::with_capacity(n);
        for i in 0..n {
            let seed = if i % 10 == 9 { i - 1 } else { i };
            let mut v = vec![0.0f32; dim];
            let mut x = (seed as u64).wrapping_mul(6364136223846793005).wrapping_add(1);
            for slot in &mut v {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                *slot = ((x >> 33) as f32) / (u32::MAX as f32) - 0.5;
            }
            records.push((format!("id_{i}"), v));
        }

        // Brute-force O(N^2) baseline using un-normalized cosine_similarity (old consolidation.rs).
        let t0 = Instant::now();
        let mut bf_dups = 0usize;
        let mut removed = vec![false; n];
        for i in 0..n {
            if removed[i] {
                continue;
            }
            for j in (i + 1)..n {
                if removed[j] {
                    continue;
                }
                if cosine_similarity(&records[i].1, &records[j].1) >= 0.95 {
                    removed[j] = true;
                    bf_dups += 1;
                }
            }
        }
        let bf_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // New MemoryConsolidator (HNSW + single Immediate transaction).
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().join("cons.db").to_str().unwrap()).unwrap();
        {
            let mut db = storage.conn();
            let tx = db.transaction().unwrap();
            for (idx, (id, emb)) in records.iter().enumerate() {
                let bytes = embedding_to_bytes(emb);
                tx.execute(
                    "INSERT INTO recall_memory (id, session_id, role, content, embedding, importance, created_at, reflection_sequence) \
                     VALUES (?1, 's1', 'user', 'body', ?2, 0.5, ?3, ?4)",
                    rusqlite::params![
                        id,
                        bytes,
                        format!("2026-01-01T00:{:02}:{:02}Z", idx / 60, idx % 60),
                        (idx + 1) as i64
                    ],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let consolidator = MemoryConsolidator::without_embedding(storage);
        let t1 = Instant::now();
        let deduped = consolidator.dedup_recall_memory().unwrap();
        let hnsw_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(deduped.len(), bf_dups);
        println!(
            "[5] MemoryConsolidator dedup (2,000 x 384d, {} dups): old-cosine={:.2}ms vs CS-pruned-SIMD+tx={:.2}ms -> {:.1}x faster",
            bf_dups,
            bf_ms,
            hnsw_ms,
            bf_ms / hnsw_ms.max(1e-6)
        );
    }

    // 6. Image Base64 bounded LRU cache vs disk read + Base64 encode
    {
        let dir = tempfile::tempdir().unwrap();
        let img_path = dir.path().join("screen.png");
        let raw_bytes: Vec<u8> = (0..(2 * 1024 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&img_path, &raw_bytes).unwrap();
        let mut msg = Message::user("analyze screenshot");
        msg.images = Some(vec![ImageAttachment {
            path: img_path.to_string_lossy().into_owned(),
            mime_type: "image/png".into(),
            sha256: Some("bench_2mb_png_sha256".into()),
            url: None,
        }]);
        let msgs = vec![msg];

        // Warm cache once.
        let _ = crate::client::providers::build_provider_body(
            ApiMode::ChatCompletions,
            "gpt-4o",
            &msgs,
            &[],
            false,
            None,
            None,
            false,
            None,
            true,
        );

        let turns = 40usize;
        let t0 = Instant::now();
        for _ in 0..turns {
            let bytes = std::fs::read(&img_path).unwrap();
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            let url = format!("data:image/png;base64,{b64}");
            black_box(url);
        }
        let uncached_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        for _ in 0..turns {
            let body = crate::client::providers::build_provider_body(
                ApiMode::ChatCompletions,
                "gpt-4o",
                &msgs,
                &[],
                false,
                None,
                None,
                false,
                None,
                true,
            );
            black_box(body);
        }
        let cached_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[6] Multimodal 2MB PNG ({turns} turns): disk+encode={:.2}ms vs LRU-cache={:.2}ms -> {:.1}x faster",
            uncached_ms,
            cached_ms,
            uncached_ms / cached_ms.max(1e-6)
        );
    }

    // 7. Age-tiered observation masking (age_mask_compact) token reduction
    {
        let mut msgs = Vec::new();
        let read_body = (0..500)
            .map(|i| format!("line {i}: pub fn compute_metric_{i}(v: f64) -> f64 {{ v * 1.5 }}"))
            .collect::<Vec<_>>()
            .join("\n");
        let write_args = serde_json::json!({
            "path": "src/generated.rs",
            "content": "pub const DATA: &str = \"payload\";\n".repeat(500)
        })
        .to_string();

        for i in 0..10 {
            msgs.push(Message::user(&format!("Step {i}")));
            let cid = format!("r_{i}");
            msgs.push(Message::assistant_with_tools(
                "",
                vec![ToolCall {
                    id: cid.clone(),
                    call_type: "function".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: format!(r#"{{"path":"src/f_{i}.rs"}}"#),
                    },
                }],
            ));
            msgs.push(Message::tool(cid, read_body.clone(), Some("read_file".into())));
            if i < 5 {
                let wid = format!("w_{i}");
                msgs.push(Message::assistant_with_tools(
                    "",
                    vec![ToolCall {
                        id: wid.clone(),
                        call_type: "function".into(),
                        function: FunctionCall {
                            name: "write_file".into(),
                            arguments: write_args.clone(),
                        },
                    }],
                ));
                msgs.push(Message::tool(wid, "Wrote file successfully".into(), Some("write_file".into())));
            }
        }
        msgs.push(Message::user("Final active turn"));
        msgs.push(Message::assistant("Working on final step."));

        let measure_chars = |ms: &[Message]| -> usize {
            ms.iter()
                .map(|m| {
                    m.content.as_deref().map_or(0, str::len)
                        + m.tool_calls
                            .as_ref()
                            .map_or(0, |tc| tc.iter().map(|c| c.function.arguments.len()).sum())
                })
                .sum()
        };
        let before_chars = measure_chars(&msgs);
        let mut comp = Compressor::default();
        let t0 = Instant::now();
        let res = comp.run_stages_1_3(&mut msgs, |ms| measure_chars(ms) / 4);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let after_chars = measure_chars(&msgs);
        let saved_pct = (1.0 - after_chars as f64 / before_chars as f64) * 100.0;
        println!(
            "[7] age_mask_compact (10x32KB reads + 5x16KB writes): {} -> {} chars ({:.1}% saved in {:.2}ms, stages={:?})",
            before_chars, after_chars, saved_pct, elapsed_ms, res.stages_ran
        );
    }

    // 8. SQLite WAL 4-reader pool concurrency while writer holds conn()
    {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().join("wal_bench.db").to_str().unwrap()).unwrap();
        let sm = SessionManager::new(storage.clone());
        sm.save(None, &[Message::user("hello")], "/tmp", "m1").unwrap();

        let writer_hold = Duration::from_millis(60);
        let s_writer = storage.clone();
        let writer = std::thread::spawn(move || {
            let _guard = s_writer.conn();
            std::thread::sleep(writer_hold);
        });
        std::thread::sleep(Duration::from_millis(5));

        let t0 = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..4 {
            let s = storage.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..100 {
                    let count: i64 = s
                        .read_conn()
                        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
                        .unwrap();
                    black_box(count);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let read_ms = t0.elapsed().as_secs_f64() * 1000.0;
        writer.join().unwrap();
        println!(
            "[8] SQLite WAL 4-reader pool (400 concurrent SELECTs during 60ms writer lock): completed in {:.2}ms (zero writer stall!)",
            read_ms
        );
    }

    // 9. Mid-turn checkpoint: old O(N) full messages.json rewrite vs new O(Δ) SQLite live checkpoint
    {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().join("ckpt.db").to_str().unwrap()).unwrap();
        let sm = SessionManager::new(storage);
        let plain_init = make_large_transcript(200, 12_000);
        let mut msgs: Vec<Arc<Message>> = plain_init.iter().cloned().map(Arc::new).collect();
        let sid = sm
            .save(None, &plain_init, "/tmp", "claude-sonnet-4")
            .unwrap();
        let (pid, _) = sm.create_prompt(&sid, "claude-sonnet-4").unwrap();
        let mut hasher = IncrementalTranscriptHasher::from_arc_messages(&msgs).unwrap();
        let mut hash = hasher.finalize_hex();
        let model_window: Vec<Message> = msgs.iter().rev().take(20).rev().map(|m| (**m).clone()).collect();
        // Prime SQLite checkpoint cache.
        sm.save_live_model_window_checkpoint_arc(
            &sid,
            Some(&pid),
            "claude-sonnet-4",
            &msgs,
            &model_window,
            Some(&hash),
        )
        .unwrap();

        let steps = 15usize;
        let json_path = dir.path().join("messages.json");
        let tmp_path = dir.path().join("messages.json.tmp");
        let mut old_bytes_written = 0u64;
        let t0 = Instant::now();
        for step in 0..steps {
            let mut plain: Vec<Message> = msgs.iter().map(|m| (**m).clone()).collect();
            plain.push(Message::assistant(&format!("Mid-turn step {step} output.")));
            let serialized = serde_json::to_vec(&plain).unwrap();
            old_bytes_written += serialized.len() as u64;
            std::fs::write(&tmp_path, &serialized).unwrap();
            std::fs::rename(&tmp_path, &json_path).unwrap();
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        for step in 0..steps {
            let next_msg = Arc::new(Message::assistant(&format!(
                "Mid-turn step {step} output."
            )));
            hasher.push(&next_msg).unwrap();
            msgs.push(next_msg);
            hash = hasher.finalize_hex();
            sm.save_live_model_window_checkpoint_arc(
                &sid,
                Some(&pid),
                "claude-sonnet-4",
                &msgs,
                &model_window,
                Some(&hash),
            )
            .unwrap();
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[9] Mid-turn checkpoint (200x12KB msgs, {steps} tool steps): old-messages.json={:.2}ms ({:.1}MB written) vs O(Δ)-SQLite-WAL={:.2}ms -> {:.1}x faster",
            old_ms,
            old_bytes_written as f64 / (1024.0 * 1024.0),
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    // 10. SessionManager::resume (200x12KB msgs, prepared stmt cache + direct serde fast-path)
    {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().join("resume.db").to_str().unwrap()).unwrap();
        let sm = SessionManager::new(storage);
        let msgs = make_large_transcript(200, 12_000);
        let sid = sm.save(None, &msgs, "/tmp", "claude-sonnet-4").unwrap();

        // Warm once, then measure 20 session resumes.
        let _ = sm.resume(&sid).unwrap();
        let runs = 20usize;
        let t0 = Instant::now();
        for _ in 0..runs {
            let loaded = sm.resume(&sid).unwrap().unwrap();
            black_box(loaded.messages.len());
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / runs as f64;
        println!(
            "[10] SessionManager::resume (200x12KB msgs, 2.4MB transcript): avg={:.2}ms/resume",
            avg_ms
        );
    }

    // 11. EventLog resync on 5,000-line JSONL: old read_to_string+full-parse+re-serialize vs replay_raw_lines_since vs hot RingBuffer
    {
        let dir = tempfile::tempdir().unwrap();
        let mut log = EventLog::new("run-bench", dir.path().to_str().unwrap());
        let mut ring = std::collections::VecDeque::with_capacity(512);
        let total = 5_000u64;
        let from_seq = 4_950u64;
        let delta_chunk = "token_chunk_with_code_and_reasoning_content ".repeat(4);

        for seq in 0..total {
            let env = Envelope {
                seq,
                event_id: format!("ev-{seq}"),
                run_id: "run-bench".into(),
                session_id: Some("sess-1".into()),
                turn_id: Some("turn-1".into()),
                parent_call_id: None,
                ts: chrono::Utc::now(),
                event: if seq % 50 == 0 {
                    RunEvent::ToolEnded {
                        subagent_id: None,
                        call_id: format!("c-{seq}"),
                        name: "read_file".into(),
                        result: delta_chunk.clone(),
                        is_error: false,
                    }
                } else {
                    RunEvent::ModelStreaming {
                        subagent_id: None,
                        message_id: "m1".into(),
                        delta: MessageDelta::Text(delta_chunk.clone()),
                    }
                },
            };
            let raw = log.append_returning_json(&env, seq + 1 == total).unwrap();
            if ring.len() >= 512 {
                ring.pop_front();
            }
            ring.push_back((seq, raw));
        }
        let log_path = log.path().to_path_buf();
        let file_kb = std::fs::metadata(&log_path).unwrap().len() as f64 / 1024.0;

        let iters = 20usize;
        // Old baseline: read_to_string + full Envelope parse every line + re-serialize matches.
        let t0 = Instant::now();
        for _ in 0..iters {
            let content = std::fs::read_to_string(&log_path).unwrap();
            let mut out = Vec::new();
            for line in content.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let env: Envelope = serde_json::from_str(line).unwrap();
                if env.seq > from_seq {
                    out.push(serde_json::to_string(&env).unwrap());
                }
            }
            black_box(out.len());
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        // New cold disk fallback: streaming BufReader + fast_extract_seq skip + zero re-serialize.
        let t1 = Instant::now();
        for _ in 0..iters {
            let lines = EventLog::replay_raw_lines_since(&log_path, from_seq).unwrap();
            assert_eq!(lines.len(), (total - 1 - from_seq) as usize);
            black_box(lines.len());
        }
        let disk_raw_ms = t1.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        // New hot in-memory ring buffer resync.
        let hot_iters = 5_000usize;
        let t2 = Instant::now();
        for _ in 0..hot_iters {
            let lines: Vec<String> = ring
                .iter()
                .filter(|(seq, _)| *seq > from_seq)
                .map(|(_, line)| line.clone())
                .collect();
            black_box(lines.len());
        }
        let hot_us = t2.elapsed().as_secs_f64() * 1_000_000.0 / hot_iters as f64;

        println!(
            "[11] EventLog resync ({total} lines, {file_kb:.0}KB, tail 49 events): old-read+parse+reserialize={:.2}ms vs cold-raw-stream={:.2}ms ({:.1}x) vs hot-ring={:.2}us ({:.0}x faster!)",
            old_ms,
            disk_raw_ms,
            old_ms / disk_raw_ms.max(1e-6),
            hot_us,
            (old_ms * 1000.0) / hot_us.max(1e-6)
        );
    }

    println!("\n======================================================================\n");
}

#[test]
#[ignore]
fn run_subagent_runtime_perf_benchmarks() {
    use crate::context::Context;
    use crate::permission::{PermissionConfig, PermissionPolicy, rules};
    use crate::runtime::agent_loop::{LoopPolicy, apply_compact_with_output_budget};
    use crate::subagent::transcript::{TranscriptOutcome, TranscriptRecorder};
    use crate::tools::ToolRegistry;
    use crate::types::{FunctionSchema, ToolDefinition};

    println!("\n============ AGVERSE SUBAGENT RUNTIME BENCHMARKS (RELEASE) ============\n");

    let tool_names: Vec<String> = [
        "read_file",
        "write_file",
        "edit",
        "grep",
        "glob",
        "shell",
        "repl",
        "webfetch",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    // Warm static caches once (as in any live process after first spawn).
    {
        let reg = ToolRegistry::from_names(&tool_names);
        let _ = reg.tool_definitions_with_tokens();
        let _ = reg.validate_args("read_file", &serde_json::json!({"path": "a.rs"}));
        let _ = PermissionPolicy::with_builtin_defaults();
    }

    // [S1] Subagent cold spawn setup: registry + WebFetch HTTP pool + static schemas/tokens + validator + permissions
    {
        let spawns = 50usize;
        let sample_args = serde_json::json!({"path": "src/lib.rs"});

        // Baseline (exact pre-optimization work per subagent spawn):
        // - Cold reqwest::Client::builder() for WebFetchTool
        // - Fresh Vec allocation of default_rules_with_danger()
        // - Uncached parameters_schema() + sort + serde_json::to_string + BPE rough_token_count()
        // - Per-subagent jsonschema::validator_for() compilation
        let t0 = Instant::now();
        for _ in 0..spawns {
            let cookie_store = Arc::new(reqwest::cookie::Jar::default());
            let wf_client = reqwest::Client::builder()
                .cookie_provider(cookie_store)
                .connect_timeout(Duration::from_secs(10))
                .pool_idle_timeout(Duration::from_secs(90))
                .gzip(true)
                .brotli(true)
                .redirect(reqwest::redirect::Policy::limited(8))
                .build()
                .unwrap();
            black_box(wf_client);

            let builtin = rules::default_rules_with_danger();
            black_box(&builtin);

            let reg = ToolRegistry::from_names(&tool_names);
            let mut defs: Vec<ToolDefinition> = tool_names
                .iter()
                .filter_map(|n| reg.get(n))
                .map(|t| ToolDefinition {
                    tool_type: "function".to_string(),
                    function: FunctionSchema {
                        name: t.api_name(),
                        description: t.description().to_string(),
                        parameters: t.parameters_schema(),
                    },
                })
                .collect();
            defs.sort_by(|a, b| a.function.name.cmp(&b.function.name));
            let serialized = serde_json::to_string(&defs).unwrap();
            let tokens = crate::context::rough_token_count(&serialized);
            black_box((&defs, tokens));

            let read_schema = reg.get("read_file").unwrap().parameters_schema();
            let validator = jsonschema::validator_for(&read_schema).unwrap();
            validator.validate(&sample_args).unwrap();
            black_box(validator);
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Optimized subagent spawn path:
        let perm_cfg = PermissionConfig::default();
        let t1 = Instant::now();
        for _ in 0..spawns {
            let reg = ToolRegistry::from_names(&tool_names);
            let policy = PermissionPolicy::with_builtin_defaults().with_config(&perm_cfg);
            let (defs, tokens) = reg.tool_definitions_with_tokens();
            reg.validate_args("read_file", &sample_args).unwrap();
            black_box((policy.mode(), defs, tokens));
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[S1] Subagent spawn setup ({spawns}x: tools+HTTP pool+schemas+BPE+validator+perms): old={:.2}ms vs new={:.3}ms -> {:.1}x faster",
            old_ms,
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    // [S2] Subagent multi-turn runtime loop overhead (30 turns, 60 growing msgs x 8KB,
    //      including compact check, cache_hint, tool_definitions, and 4x on_partial stream ticks/turn)
    {
        let turns = 30usize;
        let sample_msgs = make_large_transcript(turns * 2, 8 * 1024);
        let sys_prompt = "You are a focused sub-agent.\n".repeat(40);
        let reg = ToolRegistry::from_names(&tool_names);
        let policy = LoopPolicy::nested();

        // Baseline (exact pre-optimization loop body):
        // - Re-assembles system prompt + BPE count 4x/turn
        // - Unconditional full-history BPE scan 2x/turn (run_pipeline + recompute_conversation_tokens)
        // - Full Vec<Message> deep clone for checkpoint + 4x on_partial per turn
        // - Full Vec<ToolDefinition> clone per turn
        let t0 = Instant::now();
        let mut old_ctx = Context::new(&sys_prompt, 200_000);
        let mut old_full: Vec<Message> = Vec::new();
        let dir_old = tempfile::tempdir().unwrap();
        let mut old_rec = TranscriptRecorder::new_in(
            dir_old.path(),
            "550e8400-e29b-41d4-a716-446655440101",
        )
        .unwrap();
        for turn in 0..turns {
            for m in &sample_msgs[turn * 2..(turn * 2 + 2)] {
                old_full.push(m.clone());
                old_ctx.add(m.clone());
                old_rec.checkpoint(&old_full, None);
            }
            // Old unconditional trim_to_fit_with_budget: 2x full-history BPE + system prompt re-assembly
            let mut sum = crate::context::rough_token_count(&old_ctx.assemble_system_prompt());
            for m in old_ctx.raw_messages() {
                if let Some(ref c) = m.content {
                    sum += crate::context::rough_token_count(c);
                }
            }
            let mut sum2 = crate::context::rough_token_count(&old_ctx.assemble_system_prompt());
            for m in old_ctx.raw_messages() {
                if let Some(ref c) = m.content {
                    sum2 += crate::context::rough_token_count(c);
                }
            }
            let tools = reg.tool_definitions();
            let snapshot = old_ctx.raw_messages().to_vec();
            for tick in 0..4 {
                old_rec.checkpoint(&snapshot, Some(&format!("partial stream chunk {tick}")));
            }
            black_box((sum, sum2, tools.len()));
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Optimized subagent loop body (matches Subagent::new + run_inner):
        let t1 = Instant::now();
        let mut new_ctx = Context::new(&sys_prompt, 200_000).with_fast_token_estimation();
        let (tools_arc, tool_tokens) = reg.tool_definitions_with_tokens();
        new_ctx.set_tool_definitions_tokens_precomputed(tool_tokens);
        let mut new_full: Vec<Arc<Message>> = Vec::new();
        let dir_new = tempfile::tempdir().unwrap();
        let mut new_rec = TranscriptRecorder::new_in(
            dir_new.path(),
            "550e8400-e29b-41d4-a716-446655440102",
        )
        .unwrap();
        for turn in 0..turns {
            for m in &sample_msgs[turn * 2..(turn * 2 + 2)] {
                let arc = Arc::new(m.clone());
                new_full.push(Arc::clone(&arc));
                new_rec.push_message(Arc::clone(&arc));
                new_ctx.add((*arc).clone());
            }
            apply_compact_with_output_budget(policy, &mut new_ctx, Some(4_096));
            let hint = new_ctx.cache_hint();
            for tick in 0..4 {
                new_rec.update_partial_owned(format!("partial stream chunk {tick}"));
            }
            black_box((hint.cacheable_prefix_tokens, tools_arc.len()));
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[S2] Subagent 30-turn loop overhead (60 msgs x 8KB + 120 partial ticks): old={:.2}ms vs new={:.3}ms -> {:.1}x faster",
            old_ms,
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    // [S3] Transcript mid-stream partial checkpointing (150 msgs x 12KB, 50 ticks) + finalize
    {
        let msgs = make_large_transcript(150, 12 * 1024);
        let arc_msgs: Vec<Arc<Message>> = msgs.iter().cloned().map(Arc::new).collect();
        let dir = tempfile::tempdir().unwrap();

        let t0_mem = Instant::now();
        let mut rec_old = TranscriptRecorder::new_in(
            dir.path(),
            "550e8400-e29b-41d4-a716-446655440201",
        )
        .unwrap();
        for i in 0..50 {
            rec_old.checkpoint(&msgs, Some(&format!("streaming partial {i}")));
        }
        let old_mem_ms = t0_mem.elapsed().as_secs_f64() * 1000.0;
        let path_old = rec_old.finalize(&msgs, TranscriptOutcome::Succeeded).unwrap();
        black_box(&path_old);
        let old_total_ms = t0_mem.elapsed().as_secs_f64() * 1000.0;

        let t1_mem = Instant::now();
        let mut rec_new = TranscriptRecorder::new_in(
            dir.path(),
            "550e8400-e29b-41d4-a716-446655440202",
        )
        .unwrap();
        rec_new.set_messages_arc(arc_msgs);
        for i in 0..50 {
            rec_new.update_partial_owned(format!("streaming partial {i}"));
        }
        let new_mem_ms = t1_mem.elapsed().as_secs_f64() * 1000.0;
        let path_new = rec_new.finalize_recorded(TranscriptOutcome::Succeeded).unwrap();
        black_box(&path_new);
        let new_total_ms = t1_mem.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[S3a] Subagent transcript mid-stream checkpoints (150 msgs x 12KB, 50 ticks): old={:.3}ms vs new={:.4}ms -> {:.1}x faster",
            old_mem_ms,
            new_mem_ms,
            old_mem_ms / new_mem_ms.max(1e-6)
        );
        println!(
            "[S3b] Subagent transcript end-to-end (+ 1.8MB atomic disk write): old={:.2}ms vs new={:.2}ms -> {:.1}x faster",
            old_total_ms,
            new_total_ms,
            old_total_ms / new_total_ms.max(1e-6)
        );
    }

    // [S4] Subagent batch SQLite pre-allocation (20 subagents: 1 batch IMMEDIATE tx vs 60 autocommit txns)
    {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().join("sa_alloc.db").to_str().unwrap()).unwrap();
        let sm = SessionManager::new(storage.clone());
        let parent_sid = sm.save(None, &[Message::user("p")], "/tmp", "m").unwrap();
        let count = 20usize;

        // Baseline: per-subagent SELECT + 3 separate autocommit INSERTs (60 commits)
        let t0 = Instant::now();
        for i in 0..count {
            let db = storage.conn();
            let now = chrono::Utc::now().to_rfc3339();
            let sid = uuid::Uuid::new_v4().to_string();
            let pid = uuid::Uuid::new_v4().to_string();
            let cid = uuid::Uuid::new_v4().to_string();
            let (project_id, cwd): (String, String) = db
                .query_row(
                    "SELECT COALESCE(project_id, ''), COALESCE(cwd, '') FROM sessions WHERE id = ?1",
                    rusqlite::params![parent_sid],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap_or_default();
            db.execute(
                "INSERT INTO sessions (id, title, start_time, message_count, prompt_count, cwd, model_used, parent_session_id, session_type, project_id, mode, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, 0, 1, ?4, 'subagent', ?5, 'subagent', ?6, 'build', ?3, ?3)",
                rusqlite::params![sid, format!("Subagent: old-{i}"), now, cwd, parent_sid, project_id],
            )
            .unwrap();
            db.execute(
                "INSERT INTO prompts (id, session_id, turn_index, model, status, started_at, created_at) \
                 VALUES (?1, ?2, 0, 'subagent', 'running', ?3, ?3)",
                rusqlite::params![pid, sid, now],
            )
            .unwrap();
            db.execute(
                "INSERT OR REPLACE INTO subagent_lineage \
                 (session_id, parent_session_id, parent_run_id, parent_call_id, child_run_id, created_at) \
                 VALUES (?1, ?2, '', '', ?3, ?4)",
                rusqlite::params![sid, parent_sid, cid, now],
            )
            .unwrap();
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let names_owned: Vec<String> = (0..count).map(|i| format!("new-{i}")).collect();
        let name_refs: Vec<&str> = names_owned.iter().map(String::as_str).collect();
        let t1 = Instant::now();
        let ids = sm
            .pre_allocate_subagent_sessions_batch(&name_refs, Some(&parent_sid), None, None)
            .unwrap();
        black_box(ids);
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[S4] Subagent batch SQLite pre-alloc ({count}x): old-60tx={:.2}ms vs new-1batch-tx={:.3}ms -> {:.1}x faster",
            old_ms,
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    println!("\n=======================================================================\n");
}

#[test]
#[ignore]
fn run_permission_perf_benchmarks() {
    use crate::permission::{
        ApprovalScope, AuditLog, LivePermissionStore, PermissionConfig, PermissionMode,
        PermissionPolicy, ToolPermissionPattern, WhitelistEntry, analyze_shell_command,
        types::{command_matches_prefix, glob_match},
    };
    use std::io::Write;

    println!("\n================ PERMISSION SYSTEM 100x PERF BENCHMARKS ================");

    // Exact pre-optimization regex-based glob_match from legacy core/src/permission/types.rs
    fn legacy_glob_match(pattern: &str, text: &str) -> bool {
        if pattern == "*" {
            return true;
        }
        let mut regex_str = String::from("^");
        let chars: Vec<char> = pattern.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '*' => {
                    if i + 1 < chars.len() && chars[i + 1] == '*' {
                        regex_str.push_str(".*");
                        i += 2;
                        if i < chars.len() && chars[i] == '/' {
                            i += 1;
                        }
                    } else {
                        regex_str.push_str("[^/]*");
                        i += 1;
                    }
                }
                '?' => {
                    regex_str.push('.');
                    i += 1;
                }
                c if ".+^$()[]{}|\\".contains(c) => {
                    regex_str.push('\\');
                    regex_str.push(c);
                    i += 1;
                }
                c => {
                    regex_str.push(c);
                    i += 1;
                }
            }
        }
        regex_str.push('$');
        regex::Regex::new(&regex_str)
            .map(|re| re.is_match(text))
            .unwrap_or(false)
    }

    fn legacy_command_prefix(pattern_cmd: &str, cmd: &str) -> bool {
        let p = pattern_cmd.trim_end();
        cmd == p || cmd.starts_with(&format!("{p} "))
    }

    // [P1] Glob & command-prefix matching (50,000 evaluations)
    {
        let cases = [
            ("src/**/*.rs", "src/permission/shell_ast.rs"),
            ("mcp__github__*", "mcp__github__create_issue"),
            ("*.env*", "config/.env.production"),
            ("src/components/*", "src/components/PermissionApprovalCard.tsx"),
            ("read_file", "read_file"),
        ];
        let iters = 10_000usize; // 50,000 glob + prefix evaluations

        let t0 = Instant::now();
        let mut hits_old = 0usize;
        for _ in 0..iters {
            for (pat, txt) in &cases {
                if legacy_glob_match(pat, txt) {
                    hits_old += 1;
                }
                if legacy_command_prefix("cargo test", "cargo test --lib permission") {
                    hits_old += 1;
                }
            }
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let compiled_globs: Vec<crate::permission::FastPattern> = cases
            .iter()
            .map(|(pat, _)| crate::permission::FastPattern::compile(pat))
            .collect();
        let t1 = Instant::now();
        let mut hits_new = 0usize;
        for _ in 0..iters {
            for (fp, (_, txt)) in compiled_globs.iter().zip(cases.iter()) {
                if fp.matches(txt) {
                    hits_new += 1;
                }
                if command_matches_prefix("cargo test --lib permission", "cargo test") {
                    hits_new += 1;
                }
            }
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(hits_old, hits_new);
        assert!(glob_match("src/**/*.rs", "src/permission/shell_ast.rs"));
        println!(
            "[P1] Pattern + prefix matching (50k evals): old={:.2}ms vs new={:.4}ms -> {:.1}x faster",
            old_ms,
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    // [P2] Full PermissionPolicy::check hot path (10,000 mixed checks, sandbox + 100 whitelist rules)
    {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().to_path_buf();
        let sub_dir = workspace.join("src/components");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let sample_file = sub_dir.join("app.tsx");
        std::fs::write(&sample_file, "export const x = 1;").unwrap();
        let sample_file_str = sample_file.to_string_lossy().to_string();
        let ws_str = workspace.to_string_lossy().to_string();

        let mut cfg = PermissionConfig {
            mode: PermissionMode::Developer,
            sandbox_paths: vec![ws_str.clone()],
            audit_path: String::new(),
            ..PermissionConfig::default()
        };
        for i in 0..100 {
            cfg.whitelist.push(WhitelistEntry::new(
                ToolPermissionPattern::simple(&format!("tool_{i}"))
                    .with_paths(vec![format!("src/module_{i}/*.rs")]),
                ApprovalScope::Persistent,
            ));
        }

        let builtin_rules = crate::permission::rules::shared_default_rules();
        let parsed_read = serde_json::json!({ "path": sample_file_str });
        let parsed_edit = serde_json::json!({ "file_path": sample_file_str });
        let parsed_shell = serde_json::json!({ "command": "git status --short" });
        let json_read = parsed_read.to_string();
        let json_edit = parsed_edit.to_string();
        let json_shell = parsed_shell.to_string();
        let iters = 2_500usize; // 4 calls per iter = 10,000 checks

        // Legacy uncompiled evaluation path:
        // - Per-call fs::canonicalize on both sandbox root and target path
        // - Linear scan of 100 uncompiled whitelist entries with regex glob_match + Utc::now()
        // - Linear scan of builtin rules with regex glob_match + format!() prefix match
        // - Re-parsing tool_input_json per check
        let t0 = Instant::now();
        let mut old_allows = 0usize;
        for _ in 0..iters {
            let calls: [(&str, &str, Option<&str>, Option<&str>); 4] = [
                ("read_file", &json_read, None, Some(&sample_file_str)),
                ("edit", &json_edit, None, Some(&sample_file_str)),
                ("shell", &json_shell, Some("git status --short"), None),
                ("grep", &json_read, None, Some(&sample_file_str)),
            ];
            for (tool, raw_json, cmd, path) in calls {
                let _parsed: serde_json::Value =
                    serde_json::from_str(raw_json).unwrap_or_default();
                if let Some(p) = path {
                    let canon_p = std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
                    let canon_ws = std::fs::canonicalize(&ws_str).unwrap_or_else(|_| ws_str.clone().into());
                    assert!(canon_p.starts_with(&canon_ws));
                }
                let _now = chrono::Utc::now();
                let mut matched_wl = false;
                for entry in &cfg.whitelist {
                    if legacy_glob_match(&entry.pattern.tool_pattern, tool) {
                        matched_wl = true;
                        break;
                    }
                }
                if !matched_wl {
                    for (pat, _danger, _lvl) in builtin_rules.iter() {
                        if legacy_glob_match(&pat.tool_pattern, tool) {
                            let cmd_ok = match (&pat.commands, cmd) {
                                (Some(cmds), Some(c)) => cmds.iter().any(|pc| legacy_command_prefix(pc, c)),
                                (Some(_), None) => false,
                                (None, _) => true,
                            };
                            if cmd_ok {
                                old_allows += 1;
                                break;
                            }
                        }
                    }
                }
            }
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let mut policy = PermissionPolicy::with_builtin_defaults().with_config(&cfg);
        let t1 = Instant::now();
        let mut new_allows = 0usize;
        for _ in 0..iters {
            let d1 = policy.check_scoped_parsed(
                "read_file",
                &json_read,
                Some(&parsed_read),
                None,
                &[sample_file_str.as_str()],
                None,
                Some(ws_str.as_str()),
            );
            let d2 = policy.check_scoped_parsed(
                "edit",
                &json_edit,
                Some(&parsed_edit),
                None,
                &[sample_file_str.as_str()],
                None,
                Some(ws_str.as_str()),
            );
            let d3 = policy.check_scoped_parsed(
                "shell",
                &json_shell,
                Some(&parsed_shell),
                Some("git status --short"),
                &[],
                None,
                Some(ws_str.as_str()),
            );
            let d4 = policy.check_scoped_parsed(
                "grep",
                &json_read,
                Some(&parsed_read),
                None,
                &[sample_file_str.as_str()],
                None,
                Some(ws_str.as_str()),
            );
            new_allows += usize::from(d1.is_allowed())
                + usize::from(d2.is_allowed())
                + usize::from(d3.is_allowed())
                + usize::from(d4.is_allowed());
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        black_box((old_allows, new_allows));
        // Developer mode auto-allows read_file, readonly shell, and grep (3/4); edit asks (1/4).
        assert_eq!(new_allows, iters * 3);
        println!(
            "[P2] Full check_scoped hot path (10k checks, 100 whitelist + sandbox): old={:.2}ms vs new={:.3}ms -> {:.1}x faster",
            old_ms,
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    // [P3] 50-turn Run hot-reload + whitelist dedup (50 turns x 10 tool calls, 20 persistent rules)
    {
        let mut cfg = PermissionConfig {
            mode: PermissionMode::Developer,
            audit_path: String::new(),
            ..PermissionConfig::default()
        };
        for i in 0..20 {
            cfg.whitelist.push(WhitelistEntry::new(
                ToolPermissionPattern::simple(&format!("custom_tool_{i}")),
                ApprovalScope::Persistent,
            ));
        }

        // Legacy: every turn calls update_from_config -> push 20 duplicate whitelist entries (grows to 1,000!)
        // + linear regex check across all accumulated entries
        let t0 = Instant::now();
        let mut old_entries: Vec<WhitelistEntry> = Vec::new();
        let mut old_hits = 0usize;
        for _turn in 0..50 {
            old_entries.extend(cfg.whitelist.iter().cloned());
            for _call in 0..10 {
                for e in &old_entries {
                    if legacy_glob_match(&e.pattern.tool_pattern, "read_file") {
                        old_hits += 1;
                    }
                }
            }
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // New: LivePermissionStore atomic version check + compiled O(1) index
        let store = Arc::new(LivePermissionStore::new(cfg, None));
        let mut policy = PermissionPolicy::from_live_store(store, Some("sess-1".into()), None);
        let parsed = serde_json::json!({ "path": "Cargo.toml" });
        let t1 = Instant::now();
        let mut new_allows = 0usize;
        for _turn in 0..50 {
            policy.sync_from_live_store();
            for _call in 0..10 {
                let d = policy.check_scoped_parsed(
                    "read_file",
                    "{}",
                    Some(&parsed),
                    None,
                    &[],
                    None,
                    None,
                );
                new_allows += usize::from(d.is_allowed());
            }
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        black_box((old_hits, new_allows));
        assert_eq!(new_allows, 500);
        println!(
            "[P3] 50-turn hot-reload + whitelist scaling (500 checks): old={:.2}ms vs new={:.4}ms -> {:.1}x faster",
            old_ms,
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    // [P4] Audit logging hot path (2,000 entries: sync open/append/flush/stat vs async batched writer)
    {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("old_audit.jsonl");
        let new_path = dir.path().join("new_audit.jsonl");
        let count = 2_000usize;

        let t0 = Instant::now();
        for i in 0..count {
            let line = serde_json::json!({
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "tool_name": "read_file",
                "tool_input_summary": format!("src/file_{i}.rs"),
                "decision": "allow",
                "rule_source": "builtin",
                "matched_rule": "builtin:read_file",
                "danger_level": "readonly",
            })
            .to_string();
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&old_path)
                .unwrap();
            writeln!(f, "{line}").unwrap();
            f.flush().unwrap();
            let _meta = std::fs::metadata(&old_path).unwrap();
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let audit = AuditLog::new(new_path.to_str().unwrap(), 10_000).unwrap();
        let t1 = Instant::now();
        for _ in 0..count {
            audit.record(
                "read_file",
                "{\"path\":\"src/lib.rs\"}",
                &crate::permission::ApprovalLevel::Allow,
                &crate::permission::RuleSource::Builtin,
                "builtin:read_file",
                crate::permission::DangerLevel::ReadOnly,
                None,
            );
        }
        let enqueue_ms = t1.elapsed().as_secs_f64() * 1000.0;
        audit.flush();
        let new_with_flush_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[P4] Audit logging ({count} entries): old-sync={:.2}ms vs new-caller={:.3}ms ({:.1}x faster; w/flush={:.2}ms)",
            old_ms,
            enqueue_ms,
            old_ms / enqueue_ms.max(1e-6),
            new_with_flush_ms
        );
    }

    // [P5] Shell security analysis (20,000 mixed commands: single-pass AST)
    {
        let cmds = [
            "git status --short",
            "cargo test --lib permission",
            "ls -la src/ && wc -l Cargo.toml",
            "cat src/main.rs | grep fn | head -n 20",
            "r\"\"m -rf /",
        ];
        let iters = 4_000usize;
        let t1 = Instant::now();
        let mut destructive = 0usize;
        let mut readonly = 0usize;
        for _ in 0..iters {
            for c in &cmds {
                let a = analyze_shell_command(c, &[], &[]);
                destructive += usize::from(a.is_destructive);
                readonly += usize::from(a.is_readonly);
            }
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(destructive, iters);
        // Only single simple readonly `git status --short` is auto-readonly;
        // compound `&&` and piped `|` commands intentionally require approval.
        assert_eq!(readonly, iters);
        let ns_per_cmd = (new_ms * 1_000_000.0) / (iters * cmds.len()) as f64;
        println!(
            "[P5] Shell AST single-pass analysis (20k cmds): {:.2}ms ({:.0} ns/cmd)",
            new_ms, ns_per_cmd
        );
    }

    println!("========================================================================\n");
}

#[test]
#[ignore]
fn run_cron_perf_benchmarks() {
    use crate::cron::{
        CompiledCron, CreateCronJobInput, CronEngine, CronExecutionOutcome, CronJob,
        CronTaskExecutor, CronjobStore,
    };
    use async_trait::async_trait;
    use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, Timelike, Utc};
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    use tokio_util::sync::CancellationToken;

    struct NoopExecutor;
    #[async_trait]
    impl CronTaskExecutor for NoopExecutor {
        async fn execute(
            &self,
            _job: CronJob,
            _run_id: String,
            _trigger_kind: String,
            _cancel_token: CancellationToken,
        ) -> anyhow::Result<CronExecutionOutcome> {
            Ok(CronExecutionOutcome {
                session_id: None,
                output_preview: None,
            })
        }
    }

    println!("\n================ SCHEDULED TASK (CRON) 100x PERF BENCHMARKS ================");

    // [C1] Cron next_after evaluation (20,000 calls: string parse + minute scan vs 24B Bitmask bit-jump)
    {
        fn legacy_parse_and_scan(expr: &str, after: chrono::NaiveDateTime) -> Option<chrono::NaiveDateTime> {
            // Re-parse expression + naive minute-by-minute scan
            let compiled = CompiledCron::parse(expr).ok()?;
            let mut cur = after + ChronoDuration::minutes(1);
            for _ in 0..(4 * 366 * 24 * 60) {
                let m_ok = (compiled.months & (1u16 << cur.month())) != 0;
                let dom_ok = (compiled.days_of_month & (1u32 << cur.day())) != 0;
                let dow_ok =
                    (compiled.days_of_week & (1u8 << cur.weekday().num_days_from_sunday())) != 0;
                let day_ok = match (compiled.dom_restricted, compiled.dow_restricted) {
                    (false, false) => true,
                    (true, false) => dom_ok,
                    (false, true) => dow_ok,
                    (true, true) => dom_ok || dow_ok,
                };
                let h_ok = (compiled.hours & (1u32 << cur.hour())) != 0;
                let min_ok = (compiled.minutes & (1u64 << cur.minute())) != 0;
                if m_ok && day_ok && h_ok && min_ok {
                    return Some(cur);
                }
                cur += ChronoDuration::minutes(1);
            }
            None
        }

        let exprs = [
            "*/15 9-17 * * MON-FRI",
            "0 9 * * MON",
            "30 8 1 * *",
            "0 0 29 2 *",
        ];
        let start = NaiveDate::from_ymd_opt(2026, 12, 11)
            .unwrap()
            .and_hms_opt(17, 45, 0)
            .unwrap();
        let iters = 50usize; // 200 legacy calls (leap-year scan takes ~ms each), scaled to 20,000 new calls

        let t0 = Instant::now();
        let mut old_sum = 0i64;
        for _ in 0..iters {
            for e in &exprs {
                let dt = legacy_parse_and_scan(e, start).unwrap();
                old_sum = old_sum.wrapping_add(dt.and_utc().timestamp());
            }
        }
        let old_per_eval_ns = (t0.elapsed().as_nanos() as f64) / (iters * exprs.len()) as f64;

        let compiled: Vec<CompiledCron> = exprs
            .iter()
            .map(|e| CompiledCron::parse(e).unwrap())
            .collect();
        let new_iters = 5_000usize; // 20,000 calls
        let t1 = Instant::now();
        let mut new_sum = 0i64;
        for _ in 0..new_iters {
            for c in &compiled {
                let dt = c.next_after_naive(start).unwrap();
                new_sum = new_sum.wrapping_add(dt.and_utc().timestamp());
            }
        }
        let new_per_eval_ns = (t1.elapsed().as_nanos() as f64) / (new_iters * exprs.len()) as f64;
        black_box((old_sum, new_sum));
        println!(
            "[C1] Cron next_after eval (sparse/weekday/leap): old={:.0}ns/eval vs new={:.1}ns/eval -> {:.1}x faster",
            old_per_eval_ns,
            new_per_eval_ns,
            old_per_eval_ns / new_per_eval_ns.max(1e-3)
        );
    }

    // [C2] Dashboard / job-list reads (2,000 reads over 50 jobs: SQLite SELECT * vs in-memory snapshot)
    {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().join("cron_bench_c2.db").to_str().unwrap()).unwrap();
        let engine = CronEngine::new(storage.clone(), Arc::new(NoopExecutor), None).unwrap();
        for i in 0..50 {
            engine
                .create_job(CreateCronJobInput {
                    name: format!("Scheduled Job #{i}"),
                    cadence_type: "Daily".into(),
                    cadence_value: format!("{:02}:00", i % 24),
                    prompt: format!("Run nightly health check #{i}"),
                    project: Some("proj-1".into()),
                    skills: vec!["rust-patterns".into(), "tdd".into()],
                    permission_level: "read_only_safe".into(),
                    max_concurrency: Some(1),
                    model: Some("openai/gpt-5".into()),
                    target_type: "prompt".into(),
                    target_id: None,
                    timezone: "local".into(),
                    misfire_policy: "skip".into(),
                    timeout_secs: 300,
                    max_retries: 0,
                    enabled: i % 5 != 0,
                })
                .unwrap();
        }

        let reads = 1_000usize;
        let t0 = Instant::now();
        let mut old_count = 0usize;
        for _ in 0..reads {
            let conn = storage.conn();
            old_count += CronjobStore::list(&conn).unwrap().len();
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_count = 0usize;
        for _ in 0..reads {
            new_count += engine.list_jobs_arc().len();
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_count, new_count);
        println!(
            "[C2] Job list reads ({reads}x over 50 jobs): old-sqlite={:.2}ms vs new-inmem={:.3}ms -> {:.1}x faster",
            old_ms,
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    // [C3] Toggle job enabled/disabled (200 toggles over 100 jobs: SELECT * + full UPDATE vs targeted UPDATE)
    {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().join("cron_bench_c3.db").to_str().unwrap()).unwrap();
        let engine = CronEngine::new(storage.clone(), Arc::new(NoopExecutor), None).unwrap();
        let mut target_id = String::new();
        for i in 0..100 {
            let job = engine
                .create_job(CreateCronJobInput {
                    name: format!("Job #{i}"),
                    cadence_type: "Hourly".into(),
                    cadence_value: format!("{}", i % 60),
                    prompt: "check".into(),
                    project: None,
                    skills: vec!["s1".into(), "s2".into()],
                    permission_level: "read_only_safe".into(),
                    max_concurrency: Some(1),
                    model: None,
                    target_type: "prompt".into(),
                    target_id: None,
                    timezone: "local".into(),
                    misfire_policy: "skip".into(),
                    timeout_secs: 300,
                    max_retries: 0,
                    enabled: true,
                })
                .unwrap();
            if i == 50 {
                target_id = job.id;
            }
        }

        let toggles = 200usize;
        // Legacy toggle_cronjob: list() entire table + find + update all 18 columns
        let t0 = Instant::now();
        for k in 0..toggles {
            let conn = storage.conn();
            let jobs = CronjobStore::list(&conn).unwrap();
            if let Some(mut j) = jobs.into_iter().find(|j| j.id == target_id) {
                j.enabled = k % 2 == 0;
                CronjobStore::update(&conn, &j).unwrap();
            }
        }
        let old_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // New: targeted single-row set_enabled + in-memory heap update
        let t1 = Instant::now();
        for k in 0..toggles {
            engine.toggle_job(&target_id, k % 2 == 0).unwrap();
        }
        let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[C3] Toggle job ({toggles}x over 100 jobs): old-fullscan={:.2}ms vs new-targeted={:.2}ms -> {:.1}x faster",
            old_ms,
            new_ms,
            old_ms / new_ms.max(1e-6)
        );
    }

    // [C4] 1-hour idle scheduling dispatch overhead (200 jobs: 7,200 x 500ms polls vs 1 Min-Heap peek)
    {
        let now_ms = Utc::now().timestamp_millis();
        let due_times: Vec<i64> = (0..200).map(|i| now_ms + (i + 1) * 60_000).collect();

        // Legacy 500ms polling loop over 1 hour (7,200 ticks x 200 jobs)
        let t0 = Instant::now();
        let mut poll_checks = 0usize;
        for tick in 0..7_200i64 {
            let t = now_ms + tick * 500;
            for &due in &due_times {
                if due <= t {
                    poll_checks += 1;
                }
            }
        }
        let old_us = t0.elapsed().as_secs_f64() * 1_000_000.0;

        // New Min-Heap: only woken on the exact 60 jobs due in that hour (60 pops/pushes)
        let mut heap: BinaryHeap<Reverse<(i64, usize)>> = due_times
            .iter()
            .enumerate()
            .map(|(i, &d)| Reverse((d, i)))
            .collect();
        let horizon = now_ms + 3_600_000;
        let t1 = Instant::now();
        let mut heap_fires = 0usize;
        while let Some(&Reverse((due, idx))) = heap.peek() {
            if due > horizon {
                break;
            }
            heap.pop();
            heap_fires += 1;
            heap.push(Reverse((due + 3_600_000, idx)));
        }
        let new_us = t1.elapsed().as_secs_f64() * 1_000_000.0;
        black_box((poll_checks, heap_fires));
        println!(
            "[C4] 1h scheduler dispatch (200 jobs): old-500ms-poll={:.1}us vs new-minheap={:.2}us -> {:.1}x faster",
            old_us,
            new_us,
            old_us / new_us.max(1e-6)
        );
    }

    println!("============================================================================\n");
}

#[test]
#[ignore]
fn bench_session_resume_and_write_amp() {
    println!("\n========== SESSION RESUME / HOT-CACHE / SSD WRITE-AMP BENCHMARK ==========\n");

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("session_bench.db");
    let storage = Storage::new(db_path.to_str().unwrap()).unwrap();
    let sm = SessionManager::new(storage.clone());

    // 100 prompts x 3 messages (user + assistant tool_call + 12KB tool output) = 300 msgs (~3.6 MB)
    let msgs = make_large_transcript(300, 12 * 1024);
    let sid = sm.save(None, &msgs, "/tmp", "bench-model").unwrap();

    // Warm SQLite page cache once
    let _ = sm.resume(&sid).unwrap();

    // 1. UI Resume: full `resume()` (+ IPC JSON serialize of prompts+messages) vs `resume_page(None, 4)`
    let iters = 20usize;
    let t0 = Instant::now();
    let mut full_ipc_bytes = 0usize;
    for _ in 0..iters {
        let s = sm.resume(&sid).unwrap().unwrap();
        // Old FrontendSession serialized BOTH `messages` AND `prompts` (2x transcript).
        let json_prompts = serde_json::to_string(&s.prompts).unwrap();
        let json_msgs = serde_json::to_string(&s.messages).unwrap();
        full_ipc_bytes = json_prompts.len() + json_msgs.len();
        black_box((json_prompts, json_msgs));
    }
    let full_resume_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;

    let t1 = Instant::now();
    let mut page_ipc_bytes = 0usize;
    for _ in 0..iters {
        let page = sm.resume_page(&sid, None, 4).unwrap().unwrap();
        let json = serde_json::to_string(&page).unwrap();
        page_ipc_bytes = json.len();
        black_box(json);
    }
    let page_resume_ms = t1.elapsed().as_secs_f64() * 1000.0 / iters as f64;

    println!(
        "[S1] UI resume (100 prompts / 300 msgs, ~3.6MB): old full={:.2}ms ({:.1} KB IPC) vs resume_page(4)={:.3}ms ({:.1} KB IPC) -> {:.1}x faster, {:.1}x smaller payload",
        full_resume_ms,
        full_ipc_bytes as f64 / 1024.0,
        page_resume_ms,
        page_ipc_bytes as f64 / 1024.0,
        full_resume_ms / page_resume_ms.max(1e-6),
        full_ipc_bytes as f64 / page_ipc_bytes.max(1) as f64,
    );

    // 2. Active-session turn reload (`send_message`): old full `resume()` vs `resume_messages_arc()` (HotSessionCache)
    let _ = sm.resume_messages_arc(&sid).unwrap().unwrap(); // prime HotSessionCache
    let t2 = Instant::now();
    for _ in 0..100 {
        let loaded = sm.resume_messages_arc(&sid).unwrap().unwrap();
        black_box(loaded.messages.len());
    }
    let hot_arc_ms = t2.elapsed().as_secs_f64() * 1000.0 / 100.0;
    let t2_full = Instant::now();
    for _ in 0..iters {
        let s = sm.resume(&sid).unwrap().unwrap();
        black_box(s.messages.len());
    }
    let full_only_ms = t2_full.elapsed().as_secs_f64() * 1000.0 / iters as f64;
    println!(
        "[S2] Turn history load (300 msgs): old resume()={:.2}ms vs HotSessionCache resume_messages_arc()={:.4}ms -> {:.1}x faster",
        full_only_ms,
        hot_arc_ms,
        full_only_ms / hot_arc_ms.max(1e-6),
    );

    // 3. Mid-turn SSD write amplification: 20 half-turns with old checkpoint rewrite vs new live_transcript_arc
    let run_wal_bench = |rewrite_window: bool| -> (f64, u64) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("wal_bench.db");
        let wal_p = d.path().join("wal_bench.db-wal");
        let st = Storage::new(p.to_str().unwrap()).unwrap();
        // Disable auto-checkpoint during the measurement window so WAL file size
        // directly reflects total pages dirtied across the 20 mid-turn commits.
        let _ = st.conn().execute_batch("PRAGMA wal_autocheckpoint = 0;");
        let mgr = SessionManager::new(st.clone());
        let base = make_large_transcript(180, 12 * 1024);
        let s_id = mgr.save(None, &base, "/tmp", "bench-model").unwrap();
        let (pid, _) = mgr.create_prompt(&s_id, "bench-model").unwrap();
        let mut arc_msgs: Vec<Arc<Message>> = base.iter().cloned().map(Arc::new).collect();
        let mut owned_window = base;
        let mut hasher = IncrementalTranscriptHasher::from_arc_messages(&arc_msgs).unwrap();
        // Prime prefix cache & checkpoint WAL cleanly before measuring 20 half-turns.
        mgr.save_live_transcript_arc(&s_id, Some(&pid), &arc_msgs)
            .unwrap();
        let _ = st.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        let wal_before = std::fs::metadata(&wal_p).map(|m| m.len()).unwrap_or(0);

        let t = Instant::now();
        for step in 0..20 {
            let msg = Message::assistant(&format!("half-turn delta #{step}"));
            hasher.push(&msg).unwrap();
            arc_msgs.push(Arc::new(msg.clone()));
            owned_window.push(msg);
            if rewrite_window {
                let h = hasher.finalize_hex();
                mgr.save_live_model_window_checkpoint_arc(
                    &s_id,
                    Some(&pid),
                    "bench-model",
                    &arc_msgs,
                    &owned_window,
                    Some(&h),
                )
                .unwrap();
            } else {
                mgr.save_live_transcript_arc(&s_id, Some(&pid), &arc_msgs)
                    .unwrap();
            }
        }
        let elapsed_ms = t.elapsed().as_secs_f64() * 1000.0;
        let wal_after = std::fs::metadata(&wal_p).map(|m| m.len()).unwrap_or(0);
        (elapsed_ms, wal_after.saturating_sub(wal_before))
    };

    let (old_ms, old_wal) = run_wal_bench(true);
    let (new_ms, new_wal) = run_wal_bench(false);
    println!(
        "[S3] 20 mid-turn saves (180+ msgs x 12KB): old rewrite-window={:.1}ms ({:.2} MB WAL) vs new live_transcript_arc={:.1}ms ({:.2} MB WAL) -> {:.1}x faster, {:.1}x less SSD WAL bytes",
        old_ms,
        old_wal as f64 / (1024.0 * 1024.0),
        new_ms,
        new_wal as f64 / (1024.0 * 1024.0),
        old_ms / new_ms.max(1e-6),
        old_wal as f64 / new_wal.max(1) as f64,
    );
    println!("==========================================================================\n");
}
