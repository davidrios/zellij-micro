#[allow(unused_imports)]
use zellij_utils::consts::{
    session_info_cache_file_name, session_info_folder_for_session, session_layout_cache_file_name,
    VERSION, ZELLIJ_SESSION_INFO_CACHE_DIR, ZELLIJ_SOCK_DIR,
};
#[allow(unused_imports)]
use zellij_utils::data::{LayoutInfo, SessionInfo};
use zellij_utils::errors::{prelude::*, BackgroundJobContext, ContextType};

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

use crate::os_input_output::PaneEnv;
use crate::panes::PaneId;
use crate::pty::PtyInstruction;
use crate::screen::ScreenInstruction;
use crate::thread_bus::Bus;
use crate::ServerInstruction;

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub enum BackgroundJob {
    DisplayPaneError(Vec<PaneId>, String),
    ReportSessionInfo(String, SessionInfo), // String - session name
    ReportLayoutInfo((String, BTreeMap<String, String>)), // BTreeMap<file_name, pane_contents>
    RunInBackground {
        command: PathBuf,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        env: PaneEnv,
    },
    RenderToClients,
    RenderToClientsNow,
    RenderToClientsAt(Instant),
    ClearCommandOutputFlash {
        pane_id: PaneId,
    },
    FlashPaneBell(Vec<PaneId>),
    StopFlashPaneBell(Vec<PaneId>),
    FlashTabBell(usize),     // usize = tab_id
    StopFlashTabBell(usize), // usize = tab_id
    TrimAllocator,
    Exit,
}

impl From<&BackgroundJob> for BackgroundJobContext {
    fn from(background_job: &BackgroundJob) -> Self {
        match *background_job {
            BackgroundJob::DisplayPaneError(..) => BackgroundJobContext::DisplayPaneError,
            BackgroundJob::ReportSessionInfo(..) => BackgroundJobContext::ReportSessionInfo,
            BackgroundJob::ReportLayoutInfo(..) => BackgroundJobContext::ReportLayoutInfo,
            BackgroundJob::RunInBackground { .. } => BackgroundJobContext::RunInBackground,
            BackgroundJob::RenderToClients
            | BackgroundJob::RenderToClientsNow
            | BackgroundJob::RenderToClientsAt(_) => BackgroundJobContext::RenderToClients,
            BackgroundJob::ClearCommandOutputFlash { .. } => {
                BackgroundJobContext::ClearCommandOutputFlash
            },
            BackgroundJob::FlashPaneBell(..) => BackgroundJobContext::FlashPaneBell,
            BackgroundJob::StopFlashPaneBell(..) => BackgroundJobContext::StopFlashPaneBell,
            BackgroundJob::FlashTabBell(..) => BackgroundJobContext::FlashTabBell,
            BackgroundJob::StopFlashTabBell(..) => BackgroundJobContext::StopFlashTabBell,
            BackgroundJob::TrimAllocator => BackgroundJobContext::TrimAllocator,
            BackgroundJob::Exit => BackgroundJobContext::Exit,
        }
    }
}

static LONG_FLASH_DURATION_MS: u64 = 1000;
static TRIM_ALLOCATOR_DEBOUNCE_MS: u64 = 2000;
static STARTUP_TRIM_ALLOCATOR_DELAY_MS: u64 = 10000;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_allocator() {
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_allocator() {}
static FLASH_DURATION_MS: u64 = 400; // Doherty threshold
static SESSION_METADATA_WRITE_INTERVAL_MS: u64 = 1000;
static UPDATE_AND_REPORT_CWDS_INTERVAL_MS: u64 = 1000;
static DEFAULT_SERIALIZATION_INTERVAL: u64 = 60000;
pub const RENDER_QUIET_PERIOD: Duration = Duration::from_millis(4);
pub const RENDER_MAX_DELAY: Duration = Duration::from_millis(10);

static IMMEDIATE_RENDER_REQUESTS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingRender {
    first_request: Instant,
    last_request: Instant,
    immediate_at: Option<Instant>,
}

impl PendingRender {
    fn due(&self) -> Instant {
        let due =
            (self.last_request + RENDER_QUIET_PERIOD).min(self.first_request + RENDER_MAX_DELAY);
        match self.immediate_at {
            Some(immediate_at) => due.min(immediate_at),
            None => due,
        }
    }
}

#[derive(Debug, Default)]
struct RenderSchedule {
    pending: Option<PendingRender>,
    deferred_at: Option<Instant>,
    exiting: bool,
}

impl RenderSchedule {
    fn request(&mut self, now: Instant) -> bool {
        match self.pending.as_mut() {
            Some(pending) => {
                pending.last_request = now;
                false
            },
            None => {
                self.pending = Some(PendingRender {
                    first_request: now,
                    last_request: now,
                    immediate_at: None,
                });
                true
            },
        }
    }

    fn request_now(&mut self, now: Instant) {
        match self.pending.as_mut() {
            Some(pending) => {
                pending.last_request = now;
                pending.immediate_at = Some(now);
            },
            None => {
                self.pending = Some(PendingRender {
                    first_request: now,
                    last_request: now,
                    immediate_at: Some(now),
                });
            },
        }
    }

    fn request_at(&mut self, deadline: Instant) -> bool {
        if self.deferred_at.is_some_and(|pending| pending <= deadline) {
            return false;
        }
        self.deferred_at = Some(deadline);
        true
    }

    fn step(&mut self, now: Instant) -> RenderStep {
        if self.exiting {
            return RenderStep::Exit;
        }
        let normal_due = self.pending.map(|pending| pending.due());
        let next_due = normal_due.into_iter().chain(self.deferred_at).min();
        match next_due {
            None => RenderStep::Idle,
            Some(deadline) if deadline > now => RenderStep::WaitFor(deadline - now),
            Some(_) => {
                if normal_due.is_some_and(|due| due <= now) {
                    self.pending = None;
                }
                if self.deferred_at.is_some_and(|due| due <= now) {
                    self.deferred_at = None;
                }
                RenderStep::Render
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RenderStep {
    Render,
    WaitFor(Duration),
    Idle,
    Exit,
}

type SharedRenderSchedule = Arc<(Mutex<RenderSchedule>, std::sync::Condvar)>;

fn spawn_render_scheduler(senders: crate::thread_bus::ThreadSenders) -> SharedRenderSchedule {
    let schedule: SharedRenderSchedule = Arc::new((
        Mutex::new(RenderSchedule::default()),
        std::sync::Condvar::new(),
    ));
    let _ = thread::Builder::new().name("repaint".to_string()).spawn({
        let schedule = schedule.clone();
        move || {
            let (lock, wake) = &*schedule;
            let mut state = lock.lock().unwrap();
            loop {
                match state.step(Instant::now()) {
                    RenderStep::Exit => break,
                    RenderStep::Idle => {
                        state = wake.wait(state).unwrap();
                    },
                    RenderStep::WaitFor(duration) => {
                        state = wake.wait_timeout(state, duration).unwrap().0;
                    },
                    RenderStep::Render => {
                        drop(state);
                        if senders
                            .send_to_screen(ScreenInstruction::RenderToClients)
                            .is_err()
                        {
                            break;
                        }
                        state = lock.lock().unwrap();
                    },
                }
            }
        }
    });
    schedule
}

static COMMAND_OUTPUT_FLASH_DURATION_MS: u64 = 400;

pub(crate) fn background_jobs_main(
    bus: Bus<BackgroundJob>,
    serialization_interval: Option<u64>,
    disable_session_metadata: bool,
    session_id: String,
) -> Result<()> {
    let err_context = || "failed to write to pty".to_string();
    let mut running_jobs: HashMap<BackgroundJob, Instant> = HashMap::new();
    let current_session_name = Arc::new(Mutex::new(String::default()));
    let current_session_info = Arc::new(Mutex::new(SessionInfo::default()));
    let current_session_layout = Arc::new(Mutex::new((String::new(), BTreeMap::new())));

    let serialization_interval = serialization_interval.map(|s| s * 1000); // convert to
                                                                           // milliseconds
    let render_schedule = spawn_render_scheduler(bus.senders.clone());
    let pending_command_output_flash_clear: Arc<Mutex<HashMap<PaneId, Instant>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut flashing_pane_bells: HashMap<PaneId, Arc<AtomicBool>> = HashMap::new();
    let mut flashing_tab_bells: HashMap<usize, Arc<AtomicBool>> = HashMap::new();
    let pending_allocator_trim: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));

    // We needn't do anything with the runtime, but it should exist at this point.
    let runtime = crate::global_async_runtime::get_tokio_runtime();

    runtime.spawn(async move {
        tokio::time::sleep(Duration::from_millis(STARTUP_TRIM_ALLOCATOR_DELAY_MS)).await;
        trim_allocator();
    });

    {
        let senders = bus.senders.clone();
        let serialization_ms = serialization_interval.unwrap_or(DEFAULT_SERIALIZATION_INTERVAL);
        runtime.spawn(async move {
            let mut ticker =
                tokio::time::interval(std::time::Duration::from_millis(serialization_ms));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let _ = senders.send_to_screen(ScreenInstruction::SerializeLayoutForResurrection);
            }
        });
    }

    {
        let senders = bus.senders.clone();
        runtime.spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_millis(
                UPDATE_AND_REPORT_CWDS_INTERVAL_MS,
            ));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let _ = senders.send_to_pty(PtyInstruction::UpdateAndReportCwds);
            }
        });
    }

    let session_metadata_writer_stopped = Arc::new(Mutex::new(false));
    if !disable_session_metadata {
        let current_session_name = current_session_name.clone();
        let current_session_info = current_session_info.clone();
        let current_session_layout = current_session_layout.clone();
        let session_id = session_id.clone();
        let stopped = session_metadata_writer_stopped.clone();
        runtime.spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_millis(
                SESSION_METADATA_WRITE_INTERVAL_MS,
            ));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let keep_running = {
                    let stopped_guard = stopped.lock().unwrap();
                    if *stopped_guard {
                        false
                    } else {
                        let name = current_session_name.lock().unwrap().clone();
                        if !name.is_empty() && !session_id.is_empty() {
                            let info = current_session_info.lock().unwrap().clone();
                            let layout = current_session_layout.lock().unwrap().clone();
                            write_session_state_to_disk(session_id.clone(), info, layout);
                        }
                        true
                    }
                };
                if !keep_running {
                    return;
                }
            }
        });
    }

    loop {
        let (event, mut err_ctx) = bus.recv().with_context(err_context)?;
        err_ctx.add_call(ContextType::BackgroundJob((&event).into()));
        let job = event.clone();
        match event {
            BackgroundJob::DisplayPaneError(pane_ids, text) => {
                if job_already_running(job, &mut running_jobs) {
                    continue;
                }
                runtime.spawn({
                    let senders = bus.senders.clone();
                    async move {
                        let _ = senders.send_to_screen(
                            ScreenInstruction::AddRedPaneFrameColorOverride(
                                pane_ids.clone(),
                                Some(text),
                            ),
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(
                            LONG_FLASH_DURATION_MS,
                        ))
                        .await;
                        let _ = senders.send_to_screen(
                            ScreenInstruction::ClearPaneFrameColorOverride(pane_ids),
                        );
                    }
                });
            },
            BackgroundJob::ReportSessionInfo(session_name, session_info) => {
                *current_session_name.lock().unwrap() = session_name;
                *current_session_info.lock().unwrap() = session_info;
            },
            BackgroundJob::ReportLayoutInfo(session_layout) => {
                *current_session_layout.lock().unwrap() = session_layout;
            },
            BackgroundJob::RunInBackground {
                command,
                args,
                cwd,
                env,
            } => {
                runtime.spawn(run_in_background(command, args, cwd, env));
            },
            BackgroundJob::RenderToClients => {
                let (lock, wake) = &*render_schedule;
                if lock.lock().unwrap().request(Instant::now()) {
                    wake.notify_one();
                }
            },
            BackgroundJob::RenderToClientsAt(deadline) => {
                let (lock, wake) = &*render_schedule;
                if lock.lock().unwrap().request_at(deadline) {
                    wake.notify_one();
                }
            },
            BackgroundJob::RenderToClientsNow => {
                IMMEDIATE_RENDER_REQUESTS.fetch_add(1, Ordering::Relaxed);
                let (lock, wake) = &*render_schedule;
                lock.lock().unwrap().request_now(Instant::now());
                wake.notify_one();
            },
            BackgroundJob::ClearCommandOutputFlash { pane_id } => {
                let should_spawn = {
                    let mut pending = pending_command_output_flash_clear.lock().unwrap();
                    let current_time = Instant::now();
                    let should_spawn = !pending.contains_key(&pane_id);
                    pending.insert(pane_id, current_time);
                    should_spawn
                };

                if should_spawn {
                    runtime.spawn({
                        let senders = bus.senders.clone();
                        let pending = pending_command_output_flash_clear.clone();
                        let flash_duration =
                            Duration::from_millis(COMMAND_OUTPUT_FLASH_DURATION_MS);
                        async move {
                            tokio::time::sleep(flash_duration).await;
                            loop {
                                let next_sleep_duration = {
                                    let mut pending = pending.lock().unwrap();
                                    match pending.get(&pane_id) {
                                        Some(&last_flash_time) => {
                                            let time_since_flash =
                                                Instant::now().duration_since(last_flash_time);
                                            if time_since_flash >= flash_duration {
                                                pending.remove(&pane_id);
                                                None
                                            } else {
                                                Some(
                                                    flash_duration.saturating_sub(time_since_flash),
                                                )
                                            }
                                        },
                                        None => break,
                                    }
                                };

                                match next_sleep_duration {
                                    Some(duration) => {
                                        tokio::time::sleep(duration).await;
                                    },
                                    None => {
                                        let _ = senders.send_to_server(
                                            ServerInstruction::ClearCommandOutputFlash(pane_id),
                                        );
                                        break;
                                    },
                                }
                            }
                        }
                    });
                }
            },
            BackgroundJob::FlashPaneBell(pane_ids) => {
                let is_flashing = Arc::new(AtomicBool::new(true));
                for &pane_id in &pane_ids {
                    flashing_pane_bells.insert(pane_id, is_flashing.clone());
                }
                runtime.spawn({
                    let senders = bus.senders.clone();
                    let pane_ids_clone = pane_ids.clone();
                    let flag = is_flashing.clone();
                    async move {
                        let _ = senders.send_to_screen(
                            ScreenInstruction::AddHighlightPaneFrameColorOverride(
                                pane_ids_clone.clone(),
                                None,
                            ),
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(FLASH_DURATION_MS))
                            .await;
                        if flag.load(Ordering::SeqCst) {
                            let _ = senders.send_to_screen(
                                ScreenInstruction::ClearPaneFrameColorOverride(pane_ids_clone),
                            );
                        }
                    }
                });
            },
            BackgroundJob::StopFlashPaneBell(pane_ids) => {
                for &pane_id in &pane_ids {
                    if let Some(flag) = flashing_pane_bells.remove(&pane_id) {
                        flag.store(false, Ordering::SeqCst);
                    }
                }
                let _ = bus
                    .senders
                    .send_to_screen(ScreenInstruction::ClearPaneFrameColorOverride(pane_ids));
            },
            BackgroundJob::FlashTabBell(tab_id) => {
                let is_flashing = Arc::new(AtomicBool::new(true));
                flashing_tab_bells.insert(tab_id, is_flashing.clone());
                runtime.spawn({
                    let senders = bus.senders.clone();
                    let flag = is_flashing.clone();
                    async move {
                        let _ = senders
                            .send_to_screen(ScreenInstruction::SetTabBellFlash(tab_id, true));
                        tokio::time::sleep(std::time::Duration::from_millis(FLASH_DURATION_MS))
                            .await;
                        if flag.load(Ordering::SeqCst) {
                            let _ = senders
                                .send_to_screen(ScreenInstruction::SetTabBellFlash(tab_id, false));
                        }
                    }
                });
            },
            BackgroundJob::StopFlashTabBell(tab_id) => {
                if let Some(flag) = flashing_tab_bells.remove(&tab_id) {
                    flag.store(false, Ordering::SeqCst);
                }
                let _ = bus
                    .senders
                    .send_to_screen(ScreenInstruction::SetTabBellFlash(tab_id, false));
            },
            BackgroundJob::TrimAllocator => {
                let should_spawn = {
                    let mut pending = pending_allocator_trim.lock().unwrap();
                    let should_spawn = pending.is_none();
                    *pending = Some(Instant::now());
                    should_spawn
                };
                if should_spawn {
                    let pending = pending_allocator_trim.clone();
                    runtime.spawn(async move {
                        let debounce = Duration::from_millis(TRIM_ALLOCATOR_DEBOUNCE_MS);
                        tokio::time::sleep(debounce).await;
                        loop {
                            let remaining = {
                                let mut pending = pending.lock().unwrap();
                                match *pending {
                                    Some(last_request) => {
                                        let elapsed = Instant::now().duration_since(last_request);
                                        if elapsed >= debounce {
                                            *pending = None;
                                            None
                                        } else {
                                            Some(debounce.saturating_sub(elapsed))
                                        }
                                    },
                                    None => return,
                                }
                            };
                            match remaining {
                                Some(duration) => tokio::time::sleep(duration).await,
                                None => {
                                    trim_allocator();
                                    return;
                                },
                            }
                        }
                    });
                }
            },
            BackgroundJob::Exit => {
                *session_metadata_writer_stopped.lock().unwrap() = true;
                {
                    let (lock, wake) = &*render_schedule;
                    lock.lock().unwrap().exiting = true;
                    wake.notify_one();
                }

                // Remove the metadata cache file (keyed by session id) so the
                // session is no longer considered live; the layout file is kept
                // for resurrection.
                if !session_id.is_empty() {
                    let _ = std::fs::remove_file(session_info_cache_file_name(&session_id));
                }
                return Ok(());
            },
        }
    }
}

fn job_already_running(
    job: BackgroundJob,
    running_jobs: &mut HashMap<BackgroundJob, Instant>,
) -> bool {
    match running_jobs.get_mut(&job) {
        Some(current_running_job_start_time) => {
            if current_running_job_start_time.elapsed()
                > Duration::from_millis(LONG_FLASH_DURATION_MS)
            {
                *current_running_job_start_time = Instant::now();
                false
            } else {
                true
            }
        },
        None => {
            running_jobs.insert(job.clone(), Instant::now());
            false
        },
    }
}

fn file_content_changed(path: &std::path::Path, new_content: &[u8]) -> bool {
    match std::fs::read(path) {
        Ok(existing) => existing != new_content,
        Err(_) => true,
    }
}

pub fn write_session_state_to_disk(
    session_id: String,
    current_session_info: SessionInfo,
    current_session_layout: (String, BTreeMap<String, String>),
) {
    let metadata_cache_file_name = session_info_cache_file_name(&session_id);
    let (current_session_layout, layout_files_to_write) = current_session_layout;
    let new_metadata = current_session_info.to_string();
    if file_content_changed(&metadata_cache_file_name, new_metadata.as_bytes()) {
        let _wrote_metadata_file =
            std::fs::create_dir_all(session_info_folder_for_session(&session_id).as_path())
                .and_then(|_| std::fs::File::create(&metadata_cache_file_name))
                .and_then(|mut f| write!(f, "{}", new_metadata));
    }

    if !current_session_layout.is_empty() {
        let layout_cache_file_name = session_layout_cache_file_name(&session_id);
        if file_content_changed(&layout_cache_file_name, current_session_layout.as_bytes()) {
            let _wrote_layout_file =
                std::fs::create_dir_all(session_info_folder_for_session(&session_id).as_path())
                    .and_then(|_| std::fs::File::create(&layout_cache_file_name))
                    .and_then(|mut f| write!(f, "{}", current_session_layout));
        }
        let session_info_folder = session_info_folder_for_session(&session_id);
        for (external_file_name, external_file_contents) in layout_files_to_write {
            let external_file_path = session_info_folder.join(&external_file_name);
            if file_content_changed(&external_file_path, external_file_contents.as_bytes()) {
                std::fs::File::create(&external_file_path)
                    .and_then(|mut f| write!(f, "{}", external_file_contents))
                    .unwrap_or_else(|e| {
                        log::error!("Failed to write layout metadata file: {:?}", e);
                    });
            }
        }
    }
}

pub fn scan_session_list(
    current_session_name: &str,
    available_layouts: &[LayoutInfo],
    sock_dir: &Path,
    session_info_cache_dir: &Path,
) -> (BTreeMap<String, SessionInfo>, BTreeMap<String, Duration>) {
    let mut session_infos_on_machine = zellij_utils::sessions::read_live_session_states(
        current_session_name,
        sock_dir,
        session_info_cache_dir,
    );
    for (name, info) in session_infos_on_machine.iter_mut() {
        if name == current_session_name {
            info.available_layouts = available_layouts.to_vec();
        }
    }
    let resurrectable_sessions =
        find_resurrectable_sessions(&session_infos_on_machine, session_info_cache_dir);
    (session_infos_on_machine, resurrectable_sessions)
}

pub fn scan_session_list_default_dirs(
    current_session_name: &str,
    available_layouts: &[LayoutInfo],
) -> (BTreeMap<String, SessionInfo>, BTreeMap<String, Duration>) {
    scan_session_list(
        current_session_name,
        available_layouts,
        &*ZELLIJ_SOCK_DIR,
        &*ZELLIJ_SESSION_INFO_CACHE_DIR,
    )
}

fn find_resurrectable_sessions(
    session_infos_on_machine: &BTreeMap<String, SessionInfo>,
    session_info_cache_dir: &Path,
) -> BTreeMap<String, Duration> {
    // Cache folders are keyed by session id; map each to its display name so we
    // can compare against the (name-keyed) live set and report a readable name.
    let names_by_id = zellij_utils::session_index::session_names_by_id();
    match fs::read_dir(session_info_cache_dir) {
        Ok(files_in_session_info_folder) => {
            let files_that_are_folders = files_in_session_info_folder
                .filter_map(|f| f.ok().map(|f| f.path()))
                .filter(|f| f.is_dir());
            files_that_are_folders
                .filter_map(|folder_name| {
                    let id = folder_name.file_name()?.to_str()?.to_owned();
                    if zellij_utils::consts::is_app_socket_name(&id) {
                        return None;
                    }
                    let session_name = names_by_id.get(&id).cloned().unwrap_or_else(|| id.clone());
                    if session_infos_on_machine.contains_key(&session_name) {
                        // this is not a dead session...
                        return None;
                    }
                    let layout_file_name = folder_name.join("session-layout.kdl");
                    let ctime = match std::fs::metadata(&layout_file_name)
                        .and_then(|metadata| metadata.created())
                    {
                        Ok(created) => Some(created),
                        Err(e) => {
                            if e.kind() == std::io::ErrorKind::NotFound {
                                return None; // no layout file, cannot resurrect session, let's not
                                             // list it
                            } else {
                                log::error!(
                                    "Failed to read created stamp of resurrection file: {:?}",
                                    e
                                );
                            }
                            None
                        },
                    };
                    let elapsed_duration = ctime
                        .and_then(|ctime| ctime.elapsed().ok())
                        .unwrap_or_default();
                    Some((session_name, elapsed_duration))
                })
                .collect()
        },
        Err(e) => {
            log::error!("Failed to read session info cache dir: {:?}", e);
            BTreeMap::new()
        },
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use tempfile::tempdir;
    use zellij_utils::data::SessionInfo;

    fn make_socket(dir: &std::path::Path, name: &str) -> UnixListener {
        UnixListener::bind(dir.join(name)).expect("bind unix socket")
    }

    fn write_metadata(info_dir: &std::path::Path, session: &str, info: &SessionInfo) {
        let folder = info_dir.join(session);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("session-metadata.kdl"), info.to_string()).unwrap();
    }

    fn write_layout(info_dir: &std::path::Path, session: &str) {
        let folder = info_dir.join(session);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("session-layout.kdl"), "layout { }").unwrap();
    }

    #[test]
    fn scan_session_list_returns_empty_when_no_peers() {
        let sock_dir = tempdir().unwrap();
        let info_dir = tempdir().unwrap();
        let (live, resurrectable) = scan_session_list("me", &[], sock_dir.path(), info_dir.path());
        assert!(live.is_empty());
        assert!(resurrectable.is_empty());
    }

    #[test]
    fn scan_session_list_finds_peer_from_socket_and_metadata() {
        let sock_dir = tempdir().unwrap();
        let info_dir = tempdir().unwrap();
        let peer = "peer-alpha";
        let _listener = make_socket(sock_dir.path(), peer);
        write_metadata(info_dir.path(), peer, &SessionInfo::new(peer.to_string()));

        let (live, resurrectable) = scan_session_list("me", &[], sock_dir.path(), info_dir.path());
        assert_eq!(live.len(), 1);
        assert!(live.contains_key(peer));
        assert!(resurrectable.is_empty());
    }

    #[test]
    fn scan_session_list_finds_resurrectable_from_orphan_metadata() {
        let sock_dir = tempdir().unwrap();
        let info_dir = tempdir().unwrap();
        write_layout(info_dir.path(), "dead-beta");

        let (live, resurrectable) = scan_session_list("me", &[], sock_dir.path(), info_dir.path());
        assert!(live.is_empty());
        assert_eq!(resurrectable.len(), 1);
        assert!(resurrectable.contains_key("dead-beta"));
    }

    #[test]
    fn scan_session_list_separates_live_from_resurrectable() {
        let sock_dir = tempdir().unwrap();
        let info_dir = tempdir().unwrap();
        for name in ["live-a", "live-b", "live-c"] {
            let _listener = make_socket(sock_dir.path(), name);
            write_metadata(info_dir.path(), name, &SessionInfo::new(name.to_string()));
            std::mem::forget(_listener);
        }
        for name in ["dead-a", "dead-b"] {
            write_layout(info_dir.path(), name);
        }

        let (live, resurrectable) = scan_session_list("me", &[], sock_dir.path(), info_dir.path());
        assert_eq!(live.len(), 3);
        assert_eq!(resurrectable.len(), 2);
        for name in ["live-a", "live-b", "live-c"] {
            assert!(!resurrectable.contains_key(name));
        }
    }
}

async fn run_in_background(
    command: PathBuf,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    env: PaneEnv,
) {
    let mut process = tokio::process::Command::new(&command);
    process
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    for (name, value) in env {
        match value {
            Some(value) => process.env(name, value),
            None => process.env_remove(name),
        };
    }
    if let Some(cwd) = cwd {
        if cwd.is_dir() {
            process.current_dir(cwd);
        } else {
            log::error!(
                "Cannot run '{}' in '{}': not a folder",
                command.display(),
                cwd.display()
            );
        }
    }
    match process.output().await {
        Ok(output) if !output.status.success() => {
            log::error!(
                "Background command '{}' exited with {}: {}",
                command.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim_end()
            );
        },
        Ok(_) => {},
        Err(e) => {
            log::error!(
                "Failed to start background command '{}': {}",
                command.display(),
                e
            );
        },
    }
}

#[cfg(test)]
mod render_schedule_tests {
    use super::*;

    #[test]
    fn ordinary_render_does_not_consume_a_pending_synchronized_update_deadline() {
        let start = Instant::now();
        let first_deadline = start + Duration::from_millis(150);
        let later_deadline = first_deadline + Duration::from_millis(25);
        let mut schedule = RenderSchedule::default();

        assert!(schedule.request_at(later_deadline));
        assert!(schedule.request_at(first_deadline));
        assert!(!schedule.request_at(later_deadline));
        schedule.request_now(start);
        assert_eq!(schedule.step(start), RenderStep::Render);
        assert_eq!(
            schedule.step(start),
            RenderStep::WaitFor(first_deadline - start)
        );

        assert_eq!(schedule.step(first_deadline), RenderStep::Render);
        assert_eq!(schedule.step(first_deadline), RenderStep::Idle);
    }

    #[test]
    fn a_lone_request_renders_after_the_quiet_period() {
        let start = Instant::now();
        let mut schedule = RenderSchedule::default();
        assert!(schedule.request(start));
        assert_eq!(
            schedule.step(start),
            RenderStep::WaitFor(RENDER_QUIET_PERIOD)
        );
        assert_eq!(
            schedule.step(start + RENDER_QUIET_PERIOD),
            RenderStep::Render
        );
        assert_eq!(schedule.step(start + RENDER_QUIET_PERIOD), RenderStep::Idle);
    }

    #[test]
    fn requests_arriving_within_the_quiet_period_postpone_the_render() {
        let start = Instant::now();
        let mut schedule = RenderSchedule::default();
        assert!(schedule.request(start));
        let later = start + RENDER_QUIET_PERIOD / 2;
        assert!(!schedule.request(later));
        assert_eq!(
            schedule.step(start + RENDER_QUIET_PERIOD),
            RenderStep::WaitFor(RENDER_QUIET_PERIOD / 2)
        );
        assert_eq!(
            schedule.step(later + RENDER_QUIET_PERIOD),
            RenderStep::Render
        );
    }

    #[test]
    fn a_redraw_split_by_a_short_stall_under_load_renders_once() {
        let stall = Duration::from_millis(3);
        assert!(stall < RENDER_QUIET_PERIOD);
        let start = Instant::now();
        let mut schedule = RenderSchedule::default();
        assert!(schedule.request(start));
        assert_ne!(schedule.step(start + stall), RenderStep::Render);
        assert!(!schedule.request(start + stall));
        assert_eq!(
            schedule.step(start + stall + RENDER_QUIET_PERIOD),
            RenderStep::Render
        );
    }

    #[test]
    fn continuous_requests_still_render_once_the_maximum_delay_passes() {
        let start = Instant::now();
        let mut schedule = RenderSchedule::default();
        let step = RENDER_QUIET_PERIOD / 2;
        let mut now = start;
        schedule.request(now);
        while now < start + RENDER_MAX_DELAY {
            assert_ne!(schedule.step(now), RenderStep::Render);
            now += step;
            schedule.request(now);
        }
        assert_eq!(schedule.step(start + RENDER_MAX_DELAY), RenderStep::Render);
        assert!(schedule.request(now));
    }

    #[test]
    fn exiting_stops_the_scheduler_even_with_a_pending_render() {
        let start = Instant::now();
        let mut schedule = RenderSchedule::default();
        schedule.request(start);
        schedule.exiting = true;
        assert_eq!(schedule.step(start + RENDER_MAX_DELAY), RenderStep::Exit);
    }

    #[test]
    fn an_immediate_request_on_an_idle_schedule_renders_at_once() {
        let start = Instant::now();
        let mut schedule = RenderSchedule::default();
        schedule.request_now(start);
        assert_eq!(schedule.step(start), RenderStep::Render);
        assert_eq!(schedule.step(start), RenderStep::Idle);
    }

    #[test]
    fn an_immediate_request_makes_a_pending_render_due_at_once() {
        let start = Instant::now();
        let mut schedule = RenderSchedule::default();
        assert!(schedule.request(start));
        let later = start + RENDER_QUIET_PERIOD / 4;
        assert_eq!(
            schedule.step(later),
            RenderStep::WaitFor(RENDER_QUIET_PERIOD * 3 / 4)
        );
        schedule.request_now(later);
        assert_eq!(schedule.step(later), RenderStep::Render);
        assert_eq!(schedule.step(later), RenderStep::Idle);
    }

    #[test]
    fn a_normal_request_after_an_immediate_render_waits_for_the_quiet_period_again() {
        let start = Instant::now();
        let mut schedule = RenderSchedule::default();
        schedule.request_now(start);
        assert_eq!(schedule.step(start), RenderStep::Render);
        let later = start + RENDER_QUIET_PERIOD;
        assert!(schedule.request(later));
        assert_eq!(
            schedule.step(later),
            RenderStep::WaitFor(RENDER_QUIET_PERIOD)
        );
        assert_eq!(
            schedule.step(later + RENDER_QUIET_PERIOD),
            RenderStep::Render
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundCommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub enum BackgroundCommandError {
    Spawn(std::io::Error),
    Io(std::io::Error),
    TimedOut,
}

impl std::fmt::Display for BackgroundCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackgroundCommandError::Spawn(e) => write!(f, "failed to start command: {}", e),
            BackgroundCommandError::Io(e) => write!(f, "failed to run command: {}", e),
            BackgroundCommandError::TimedOut => write!(f, "command timed out"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BackgroundCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    pub input: Option<Vec<u8>>,
    pub timeout: Option<Duration>,
    pub raw_arg: Option<String>,
}

impl BackgroundCommand {
    pub fn shell(command_line: &str) -> Self {
        if cfg!(windows) {
            // With /S, cmd removes only the outer quotes added here, so quotes in the
            // command stay as written. /D skips AutoRun commands from the registry,
            // which would otherwise run first and add to the output.
            BackgroundCommand {
                program: "cmd".to_owned(),
                args: vec!["/D".to_owned(), "/S".to_owned(), "/C".to_owned()],
                raw_arg: Some(format!("\"{}\"", command_line)),
                ..Default::default()
            }
        } else {
            BackgroundCommand {
                program: "sh".to_owned(),
                args: vec!["-c".to_owned(), command_line.to_owned()],
                ..Default::default()
            }
        }
    }
}

pub async fn run_background_command(
    command: BackgroundCommand,
) -> std::result::Result<BackgroundCommandOutput, BackgroundCommandError> {
    use tokio::io::AsyncWriteExt;
    let mut process = tokio::process::Command::new(&command.program);
    process
        .args(&command.args)
        .envs(&command.env)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(raw_arg) = &command.raw_arg {
        #[cfg(windows)]
        process.raw_arg(raw_arg);
        #[cfg(not(windows))]
        process.arg(raw_arg);
    }
    if let Some(cwd) = &command.cwd {
        process.current_dir(cwd);
    }
    if command.input.is_some() {
        process.stdin(std::process::Stdio::piped());
    } else {
        process.stdin(std::process::Stdio::null());
    }
    let mut child = process.spawn().map_err(BackgroundCommandError::Spawn)?;
    if let (Some(input), Some(mut stdin)) = (command.input.clone(), child.stdin.take()) {
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        });
    }
    let output = child.wait_with_output();
    let output = match command.timeout {
        Some(timeout) => match tokio::time::timeout(timeout, output).await {
            Ok(output) => output,
            Err(_) => return Err(BackgroundCommandError::TimedOut),
        },
        None => output.await,
    }
    .map_err(BackgroundCommandError::Io)?;
    Ok(BackgroundCommandOutput {
        exit_code: output.status.code(),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}
