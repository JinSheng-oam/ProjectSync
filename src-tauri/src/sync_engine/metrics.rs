use crate::webdav::WebDavClient;
use std::time::Instant;

/// A pass records aggregate payload bytes read by the application, not wire bytes.
/// It deliberately does not record file names, URLs, credentials or file contents.
pub(super) struct SyncObservation<'a> {
    root_id: &'a str,
    client: &'a WebDavClient,
    started: Instant,
    phase_started: Instant,
    phase: usize,
    phase_ms: [u64; 5],
    local_files: usize,
    remote_files: usize,
    completed: bool,
}

impl<'a> SyncObservation<'a> {
    pub(super) fn new(root_id: &'a str, client: &'a WebDavClient) -> Self {
        let started = Instant::now();
        Self {
            root_id,
            client,
            started,
            phase_started: started,
            phase: 0,
            phase_ms: [0; 5],
            local_files: 0,
            remote_files: 0,
            completed: false,
        }
    }

    fn advance(&mut self, phase: usize) {
        let now = Instant::now();
        self.phase_ms[self.phase] = self.phase_ms[self.phase]
            .saturating_add(now.duration_since(self.phase_started).as_millis() as u64);
        self.phase = phase;
        self.phase_started = now;
    }

    pub(super) fn begin_local_scan(&mut self) { self.advance(1); }
    pub(super) fn begin_remote_scan(&mut self) { self.advance(2); }
    pub(super) fn begin_planning(&mut self) { self.advance(3); }
    pub(super) fn begin_execution(&mut self) { self.advance(4); }
    pub(super) fn local_files(&mut self, count: usize) { self.local_files = count; }
    pub(super) fn remote_files(&mut self, count: usize) { self.remote_files = count; }
    pub(super) fn completed(&mut self) { self.completed = true; }
}

impl Drop for SyncObservation<'_> {
    fn drop(&mut self) {
        self.advance(self.phase);
        let traffic = self.client.traffic_snapshot();
        tracing::info!(
            root_id = self.root_id,
            completed = self.completed,
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            prepare_ms = self.phase_ms[0],
            local_scan_ms = self.phase_ms[1],
            remote_scan_ms = self.phase_ms[2],
            planning_ms = self.phase_ms[3],
            execution_ms = self.phase_ms[4],
            local_files = self.local_files,
            remote_files = self.remote_files,
            dav_requests = traffic.requests,
            dav_received_body_bytes = traffic.received_body_bytes,
            dav_sent_file_bytes = traffic.sent_file_bytes,
            "sync pass metrics"
        );
    }
}
