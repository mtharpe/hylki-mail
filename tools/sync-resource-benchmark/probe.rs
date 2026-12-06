// Included as a test module in worker/imap.rs in a disposable checkout.
use super::backfill::{run_one_backfill, Backfill};
use super::connect::connect;
use super::prefetch::{queue_attachment_prefetch, run_one_prefetch};
use super::sync::load_messages;
use crate::cache::{at_rest, Cache};
use crate::config::{AccountConfig, ServerSecurity};
use crate::worker::test_support::sample_account;
use std::collections::VecDeque;
use std::time::Duration;

const COUNT: usize = 1_250;
const ATTACHMENTS: u64 = 50 * 256 * 1024;
const INBOX: &str = "INBOX";
const ACCOUNT: u32 = 1;

fn phase(name: &str) {
    println!("PHASE {name}");
    let mut ack = String::new();
    assert_ne!(std::io::stdin().read_line(&mut ack).unwrap(), 0);
}

#[test]
#[ignore = "requires the disposable TLS fixture started by run.py"]
fn sync_resource_probe() {
    let port = std::env::var("HYLKI_BENCH_PORT").unwrap().parse().unwrap();
    assert_eq!(
        std::env::var("HYLKI_BENCH_DATA").unwrap(),
        Cache::db_path()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_str()
            .unwrap()
    );
    at_rest::unlock(at_rest::Protection::Plain);
    let account = AccountConfig {
        imap_host: "127.0.0.1".into(),
        imap_port: port,
        email: "fixture@example.invalid".into(),
        username: "fixture".into(),
        password: "synthetic-password".into(),
        security: Some(ServerSecurity {
            imap_starttls: false,
            imap_accept_invalid_certs: true,
            ..Default::default()
        }),
        ..sample_account()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        phase("initial_sync");
        let cache = Cache::open().unwrap();
        let mut session = Some(connect(&account).await.unwrap());
        let messages = load_messages(ACCOUNT, session.as_mut().unwrap(), 1, INBOX, true, Some(&cache)).await.unwrap();
        assert_eq!(messages.len(), super::FIRST_PAGE as usize);
        cache.upsert_messages(ACCOUNT, INBOX, &messages);
        let mut downloads = VecDeque::new();
        queue_attachment_prefetch(&mut downloads, INBOX, &messages, Some(&cache), ACCOUNT);
        let mut jobs = VecDeque::from([Backfill {
            folder_id: 1,
            path: INBOX.into(),
            remaining: None,
            gallery: true,
            failures: 0,
        }]);
        phase("summary_backfill");
        let mut envelope = true;
        for _ in 0..10 {
            if jobs.is_empty() {
                break;
            }
            run_one_backfill(&mut jobs, &mut session, &account, ACCOUNT, Some(&cache), &mut downloads, &mut envelope, &|_| {}).await;
        }
        assert!(jobs.is_empty());
        assert_eq!(cache.count_messages(ACCOUNT, INBOX), COUNT);

        // Walk the real prefetch queue over 25-message windows so the fixture
        // has enough cached images/files to measure retention and compaction.
        phase("attachment_prefetch");
        let messages = cache.load_messages(ACCOUNT, INBOX, 1);
        for window in messages.chunks(super::PREFETCH_LIMIT) {
            queue_attachment_prefetch(&mut downloads, INBOX, window, Some(&cache), ACCOUNT);
            while !downloads.is_empty() {
                run_one_prefetch(&mut downloads, &mut session, &account, ACCOUNT, Some(&cache), &|_| {}).await;
            }
        }
        assert_eq!(cache.downloaded_size().1, ATTACHMENTS);

        phase("steady_sync");
        for _ in 0..20 {
            let recent = load_messages(ACCOUNT, session.as_mut().unwrap(), 1, INBOX, true, Some(&cache)).await.unwrap();
            assert_eq!(recent.len(), COUNT);
            cache.upsert_messages(ACCOUNT, INBOX, &recent);
            queue_attachment_prefetch(&mut downloads, INBOX, &recent, Some(&cache), ACCOUNT);
            assert!(downloads.is_empty(), "warm sync requeued attachments");
            assert_eq!(cache.downloaded_size().1, ATTACHMENTS);
            tokio::time::sleep(Duration::from_millis(125)).await;
        }

        phase("seed_legacy_bodies");
        // Seed where an older build would have stored bodies, before FTS.
        let legacy = rusqlite::Connection::open(Cache::db_path().unwrap()).unwrap();
        let text = format!("<p>{}</p>", "fixturelegacy synthetic words ".repeat(128));
        legacy.execute("WITH RECURSIVE seq(uid) AS (VALUES(1) UNION ALL SELECT uid+1 FROM seq WHERE uid < ?1)
            INSERT OR IGNORE INTO bodies(account_id, folder_path, uid, body)
            SELECT 1, 'INBOX', uid, ?2 FROM seq", rusqlite::params![COUNT, text]).unwrap();
        assert!(cache.find_body_text("fixturelegacy", COUNT).is_empty());

        phase("body_backfill_startup");
        // The application opens this same reader and stops on the first error.
        let reader = Cache::open_reader().unwrap();
        let result = std::thread::spawn(move || index_bodies(&reader)).join().unwrap();
        println!("STARTUP_BACKFILL {result:?}");
        let hits = cache.find_body_text("fixturelegacy", COUNT).len();
        match result {
            Ok(()) => assert_eq!(hits, COUNT - 50),
            Err(rusqlite::Error::SqliteFailure(code, _)) if code.code == rusqlite::ErrorCode::ReadOnly => assert_eq!(hits, 0),
            Err(error) => panic!("unexpected startup backfill failure: {error}"),
        }
        if hits == 0 {
            phase("body_backfill_writable_control");
            std::thread::spawn(|| index_bodies(&Cache::open().unwrap())).join().unwrap().unwrap();
            assert_eq!(cache.find_body_text("fixturelegacy", COUNT).len(), COUNT - 50);
        }

        phase("attachment_retention");
        // Half the attachment-bearing messages have a 2020 internal/header date.
        let removed = cache.remove_downloaded(Some(1_640_995_200)).unwrap();
        assert_eq!(removed, COUNT / 2);
        assert_eq!(cache.downloaded_size().1, ATTACHMENTS / 2);
        assert_eq!(cache.count_messages(ACCOUNT, INBOX), COUNT);
        phase("compact");
        cache.compact().unwrap();
        drop(legacy);
        drop(cache);
        phase("closed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    });
}

fn index_bodies(cache: &Cache) -> rusqlite::Result<()> {
    let mut after = 0;
    while let Some(last) = cache.index_missing_bodies(after, 100)? {
        after = last;
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
