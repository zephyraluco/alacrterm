//! Deterministic workloads without a display, network or system keychain.
use alacritty_terminal::{
    event::VoidListener,
    grid::Dimensions,
    index::{Column, Direction, Point},
    term::{
        Config, Term,
        search::{RegexIter, RegexSearch},
        test::TermSize,
    },
    vte::ansi::{Processor, StdSyncHandler},
};
use completion::candidate::{Candidate, Kind, Source, rank};
use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use sessions::session::{SessionEntry, SessionRecord, SessionTree};
use std::hint::black_box;

fn terminal(c: &mut Criterion) {
    let mut output = c.benchmark_group("ansi_output");
    let data = b"\x1b[32mINFO\x1b[0m request completed\r\n".repeat(1024);
    output.throughput(Throughput::Bytes(data.len() as u64));
    for (cols, lines) in [(80, 24), (200, 60), (400, 120)] {
        let mut term = Term::new(Config::default(), &TermSize::new(cols, lines), VoidListener);
        let mut parser = Processor::<StdSyncHandler>::new();
        output.bench_function(format!("{cols}x{lines}"), |b| {
            b.iter(|| {
                parser.advance(&mut term, black_box(&data));
            })
        });
    }
    output.finish();

    let mut search = c.benchmark_group("scrollback_search");
    for rows in [10_000, 100_000] {
        let mut term = Term::new(
            Config {
                scrolling_history: rows,
                ..Default::default()
            },
            &TermSize::new(80, 24),
            VoidListener,
        );
        let mut parser = Processor::<StdSyncHandler>::new();
        for i in 0..rows {
            parser.advance(
                &mut term,
                if i % 10 == 0 {
                    b"ERROR request failed\r\n"
                } else {
                    b"INFO request completed\r\n"
                },
            );
        }
        let start = Point::new(term.grid().topmost_line(), Column(0));
        let end = Point::new(term.grid().bottommost_line(), term.grid().last_column());
        let mut regex = RegexSearch::new("ERROR").unwrap();
        let mut run = || RegexIter::new(start, end, Direction::Right, &term, &mut regex).count();
        assert_eq!(run(), rows / 10);
        search.bench_function(BenchmarkId::from_parameter(rows), |b| b.iter(&mut run));
    }
}

fn application(c: &mut Criterion) {
    let candidates: Vec<_> = (0..1000)
        .map(|i| {
            Candidate::new(
                format!("git show {i}"),
                3,
                Kind::History,
                Source::History,
                (i * 47) % 1000,
            )
        })
        .collect();
    c.bench_function("rank_history/1000", |b| {
        b.iter_batched_ref(
            || candidates.clone(),
            |items| rank(black_box(items)),
            BatchSize::SmallInput,
        )
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions.json");
    let entries: Vec<_> = (1..=1000)
        .map(|id| {
            SessionEntry::Session(SessionRecord {
                id,
                name: format!("host-{id}"),
                user: "user".into(),
                host: "example.invalid".into(),
                port: 22,
                password: None,
                has_password: false,
                system: None,
                key_file: None,
            })
        })
        .collect();
    let mut revision = 0;
    let mut persist =
        || revision = SessionTree::persist_to_path(&path, revision, &entries, &[], &[1]).unwrap();
    persist();
    c.bench_function("save_sessions/1000", |b| b.iter(&mut persist));
}

fn runtime(c: &mut Criterion) {
    for (name, data) in [
        ("single_row", b"\rprogress 50%".as_slice()),
        ("clear_screen", b"\x1b[2J\x1b[Hready"),
    ] {
        let mut update = views::terminal::model::snapshot_workload();
        assert!(update(data) > 0);
        c.bench_function(&format!("snapshot/{name}"), |b| {
            b.iter(|| update(black_box(data)))
        });
    }
    let mut scan = views::terminal::model::scanner_workload();
    let output = b"\x1b[32mINFO\x1b[0m request completed\r\n".repeat(1024);
    c.bench_function("ssh_metadata/1024", |b| b.iter(|| scan(black_box(&output))));
    let source = (0..2000)
        .map(|i| format!("line {i}{}", if i % 2 == 0 { "\r\n" } else { "\n" }))
        .collect::<String>();
    let edited = source.replace("line 888", "modified").replace("\r\n", "\n");
    let save = views::editor::save_workload(&source);
    assert!(save(&edited) > 0);
    c.bench_function("editor_save/mixed_2000", |b| {
        b.iter(|| save(black_box(&edited)))
    });
    let settings = settings::SettingsSnapshot::parse(
        serde_json::json!({"terminal":{"font_size":14.0},"theme_mode":"dark"}),
    )
    .unwrap();
    c.bench_function("settings/patch", |b| {
        b.iter(|| {
            settings
                .patched(settings::SettingsPatch::Suggestion("automatic", false))
                .unwrap()
        })
    });
}

criterion_group!(benches, terminal, application, runtime);
criterion_main!(benches);
