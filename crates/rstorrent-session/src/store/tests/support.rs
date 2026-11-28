use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::{ConfiguredStorageRoot, SessionStore};
use crate::{AddTorrentBytesRequest, CONTROL_VERSION, Command, RequestEnvelope};

static NEXT_TEST: AtomicU64 = AtomicU64::new(0);

pub(super) fn added_torrent_id(response: &crate::ResponseEnvelope) -> String {
    match response.result.as_ref().expect("add result") {
        crate::CommandResult::AddTorrent { result } => result.torrent_id.clone(),
        crate::CommandResult::ExportMagnet { .. } => panic!("unexpected magnet export"),
    }
}

pub(super) fn only_torrent_id(store: &SessionStore) -> String {
    let snapshot = store.snapshot().expect("snapshot for sole torrent ID");
    assert_eq!(snapshot.torrents.len(), 1, "fixture must have one torrent");
    snapshot.torrents[0].torrent_id.clone()
}

pub(super) fn test_root(label: &str) -> PathBuf {
    let sequence = NEXT_TEST.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "rstorrent-session-{label}-{}-{sequence}",
        std::process::id()
    ))
}

pub(super) fn configured_root(root: &std::path::Path) -> ConfiguredStorageRoot {
    ConfiguredStorageRoot::path("downloads", root.join("payload"))
}

pub(super) fn add_request(request_id: &str) -> RequestEnvelope {
    RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::AddMagnet {
            magnet: "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213&x.pe=127.0.0.1:1"
                .to_owned(),
            storage_root: "downloads".to_owned(),
            start_content: true,
            await_file_selection: false,
            skip_files: vec![1, 3],
        },
    }
}

pub(super) fn add_hash_request(request_id: &str, value: u8) -> RequestEnvelope {
    RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::AddMagnet {
            magnet: format!(
                "magnet:?xt=urn:btih:{}&x.pe=127.0.0.1:1",
                format!("{value:02x}").repeat(20)
            ),
            storage_root: "downloads".to_owned(),
            start_content: true,
            await_file_selection: false,
            skip_files: Vec::new(),
        },
    }
}

pub(super) fn queued_ids(store: &SessionStore) -> Vec<String> {
    let mut torrents = store.snapshot().expect("queue snapshot").torrents;
    torrents.sort_unstable_by_key(|torrent| torrent.download_queue_position);
    torrents
        .into_iter()
        .filter(|torrent| torrent.download_queue_position.is_some())
        .map(|torrent| torrent.torrent_id)
        .collect()
}

pub(super) fn torrent_source() -> Vec<u8> {
    let tracker = "udp://tracker.example:6969/passkey";
    let info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let mut source = format!(
        "d8:announce{}:{tracker}7:comment17:preserve me exact4:info",
        tracker.len()
    )
    .into_bytes();
    source.extend_from_slice(info);
    source.push(b'e');
    source
}

pub(super) fn export_request(request_id: &str, torrent_id: &str) -> RequestEnvelope {
    RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::ExportMagnet {
            torrent_id: torrent_id.to_owned(),
            options: None,
        },
    }
}

pub(super) fn torrent_bytes_request(request_id: &str, source: &[u8]) -> AddTorrentBytesRequest {
    AddTorrentBytesRequest {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        storage_root: "downloads".to_owned(),
        start_content: false,
        await_file_selection: false,
        selection: crate::FileSelectionIntent::All,
        source_length: source.len() as u32,
    }
}

pub(super) fn multi_file_info() -> Vec<u8> {
    let mut info = b"d5:filesld6:lengthi4e4:pathl5:a.bineed6:lengthi4e4:pathl5:b.bineee4:name5:multi12:piece lengthi4e6:pieces40:".to_vec();
    info.extend_from_slice(&[b'a'; 20]);
    info.extend_from_slice(&[b'b'; 20]);
    info.push(b'e');
    info
}

pub(super) fn safety_command(
    store: &mut SessionStore,
    id: &str,
    command: Command,
) -> crate::ResponseEnvelope {
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: id.into(),
            expected_revision: None,
            command,
        })
        .unwrap()
}
