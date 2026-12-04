//! Live tests against a real SFTP server. Ignored by default; run with:
//!
//! ```text
//! DMS_TEST_HOST=127.0.0.1 DMS_TEST_PORT=22 DMS_TEST_USER=me DMS_TEST_PASSWORD=secret \
//!   [DMS_TEST_KEY=path DMS_TEST_KEY_PASS=pass] cargo test -- --ignored
//! ```

use super::*;

fn params() -> Option<ConnectParams> {
    let host = std::env::var("DMS_TEST_HOST").ok()?;
    Some(ConnectParams {
        host,
        port: std::env::var("DMS_TEST_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(22),
        username: std::env::var("DMS_TEST_USER").ok()?,
        auth: AuthKind::Password,
        key_path: String::new(),
        secret: std::env::var("DMS_TEST_PASSWORD").ok(),
        remote_path: String::new(),
        expected_fingerprint: None,
    })
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
#[ignore]
fn file_operations_roundtrip() {
    let Some(p) = params() else { return };
    rt().block_on(async {
        let r = Remote::connect(p).await.expect("connect");
        assert!(r.fingerprint().unwrap().starts_with("SHA256:"));

        let dir = format!("dms-test-{}", std::process::id());
        r.mkdir(&dir).await.unwrap();
        assert!(matches!(
            r.mkdir(&dir).await,
            Err(RemoteError::AlreadyExists)
        ));
        assert!(r.stat(&dir).await.unwrap().is_dir);

        // 300 KiB: several pipelined chunks plus a partial one.
        let data: Vec<u8> = (0..300 * 1024).map(|i| (i % 251) as u8).collect();
        let file = format!("{dir}/a.bin");
        let flags = OpenFlags::READ | OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
        let f = r.open(&file, flags).await.unwrap();
        r.write_at(&f, 0, &data).await.unwrap();
        r.fsync(&f).await.unwrap();

        let mut buf = vec![0u8; data.len() + 4096];
        let n = r.read_at(&f, 0, &mut buf).await.unwrap();
        assert_eq!(n, data.len());
        assert_eq!(&buf[..n], &data[..]);
        // Read in the middle, across chunk boundaries.
        let mut mid = vec![0u8; 100_000];
        assert_eq!(r.read_at(&f, 50_000, &mut mid).await.unwrap(), 100_000);
        assert_eq!(&mid[..], &data[50_000..150_000]);
        // EOF.
        assert_eq!(r.read_at(&f, data.len() as u64, &mut mid).await.unwrap(), 0);

        r.truncate(&file, Some(&f), 1000).await.unwrap();
        r.close_file(&f).await;
        assert_eq!(r.stat(&file).await.unwrap().size, 1000);

        r.set_times(&file, Some(1_600_000_000), Some(1_600_000_100))
            .await
            .unwrap();
        assert_eq!(r.stat(&file).await.unwrap().mtime, 1_600_000_100);

        let list = r.list_dir(&dir).await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "a.bin");

        // Rename, with and without overwrite.
        let other = format!("{dir}/b.bin");
        let f2 = r.open(&other, flags).await.unwrap();
        r.close_file(&f2).await;
        assert!(matches!(
            r.rename(&file, &other, false).await,
            Err(RemoteError::AlreadyExists)
        ));
        r.rename(&file, &other, true).await.unwrap();
        assert!(matches!(r.stat(&file).await, Err(RemoteError::NotFound)));
        assert_eq!(r.stat(&other).await.unwrap().size, 1000);

        assert!(matches!(
            r.remove_dir(&dir).await,
            Err(RemoteError::NotEmpty)
        ));
        r.remove_file(&other).await.unwrap();
        r.remove_dir(&dir).await.unwrap();
        assert!(r.volume_stats().await.is_some());

        // Survives a dropped connection.
        r.current.read().as_ref().unwrap().mark_dead();
        assert!(r.list_dir("").await.is_ok());
        assert_eq!(r.generation(), 2);
        r.close().await;
    });
}

#[test]
#[ignore]
fn auth_and_host_key_checks() {
    let Some(p) = params() else { return };
    rt().block_on(async {
        let good = Remote::connect(p.clone()).await.unwrap();
        let fp = good.fingerprint().unwrap();
        good.close().await;

        let pinned = ConnectParams {
            expected_fingerprint: Some(fp),
            ..p.clone()
        };
        Remote::connect(pinned).await.expect("pinned key accepted");

        let wrong_key = ConnectParams {
            expected_fingerprint: Some("SHA256:not-the-key".into()),
            ..p.clone()
        };
        assert!(matches!(
            Remote::connect(wrong_key).await,
            Err(RemoteError::HostKeyMismatch { .. })
        ));

        let wrong_pw = ConnectParams {
            secret: Some("definitely-wrong".into()),
            ..p.clone()
        };
        assert!(matches!(
            Remote::connect(wrong_pw).await,
            Err(RemoteError::AuthFailed)
        ));

        if let Ok(key) = std::env::var("DMS_TEST_KEY") {
            let k = ConnectParams {
                auth: AuthKind::KeyFile,
                key_path: key,
                secret: std::env::var("DMS_TEST_KEY_PASS").ok(),
                ..p.clone()
            };
            Remote::connect(k).await.expect("key auth");
        }
    });
}
