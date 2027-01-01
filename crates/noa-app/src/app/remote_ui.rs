//! `Attach Remote` command orchestration.
//!
//! UI state stays on the main thread. Network calls run on short-lived sync
//! workers; workers publish results into a pending table and wake winit with
//! an Eq request id. Bearer tokens are captured only by those worker closures
//! (or moved directly into the long-lived connection manager), never by
//! [`crate::UserEvent`] or a render snapshot.

use std::borrow::Cow;

use noa_ipc::WindowLayout;
use noa_ipc::layout::TabLayout;
use noa_remote::device::DeviceName;

use super::mirror_windows::WindowChoice;
use super::remote_devices::RemoteDevices;
use super::remote_viewer::{Approval, DeviceChoice, DeviceLease, DeviceMenu, UnconnectedPane};
use super::*;
use crate::events::RemoteViewerEvent;
use crate::mirror::tab_panes;
use crate::remote_attach::{
    DeviceLink, DeviceLinks, ListedPane, RemoteConnectionCredentials, RemoteEndpoint, RemotePlace,
    RemoteTarget, RemoteToken, is_another_instance,
};

const MISSING_TOKEN_MESSAGE: &str = "Set client-token or client-token-file in config.";
const MISSING_HUB_MESSAGE: &str = "Set remote-hub and remote-name in config.";
const CHOOSE_AGAIN_MESSAGE: &str = "Choose this pane from Attach Remote again.";

pub(super) type RemotePendingTable = Arc<Mutex<HashMap<u64, RemoteWorkerResult>>>;

pub(super) struct RemoteUiSession {
    pub(super) window_id: WindowId,
    phase: RemoteUiPhase,
    opened_at: Instant,
}

enum RemoteUiPhase {
    Devices(DeviceMenu),
    Approval(Approval),
    Linking(Arc<DeviceLease>),
    EndpointInput {
        buffer: String,
        validation_error: Option<String>,
    },
    Loading {
        request_id: u64,
        message: String,
    },
    Picker {
        source: RemoteSource,
        list: ListOrigin,
        picker: RemotePicker,
    },
    Retry {
        pane_id: PaneId,
        disabled_reason: Option<String>,
    },
    Error {
        message: String,
    },
    HostDevices(Box<RemoteDevices>),
}

#[derive(Clone)]
enum RemoteSource {
    Address(RemoteEndpoint),
    Device(Arc<DeviceLease>),
}

impl RemoteSource {
    fn place(&self) -> RemotePlace {
        match self {
            Self::Address(endpoint) => RemotePlace::Address(endpoint.clone()),
            Self::Device(lease) => RemotePlace::Device(lease.name().clone()),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Address(endpoint) => endpoint.authority().to_owned(),
            Self::Device(lease) => lease.name().to_string(),
        }
    }

    fn links(&self) -> DeviceLinks {
        match self {
            Self::Address(_) => DeviceLinks::new(),
            Self::Device(lease) => links_of(lease),
        }
    }

    fn access(&self, token: Option<&str>) -> Result<RemoteAccess, String> {
        match self {
            Self::Address(endpoint) => {
                let token = token
                    .filter(|token| nonempty(token).is_some())
                    .ok_or(MISSING_TOKEN_MESSAGE)?;
                Ok(RemoteAccess::Address {
                    endpoint: endpoint.clone(),
                    token: token.to_owned(),
                })
            }
            Self::Device(lease) => Ok(RemoteAccess::Device(Arc::clone(lease))),
        }
    }
}

fn links_of(lease: &Arc<DeviceLease>) -> DeviceLinks {
    let link: Arc<dyn DeviceLink> = Arc::clone(lease) as _;
    DeviceLinks::from([(lease.name().clone(), link)])
}

enum RemoteAccess {
    Address {
        endpoint: RemoteEndpoint,
        token: String,
    },
    Device(Arc<DeviceLease>),
}

impl RemoteAccess {
    fn connect(&self) -> Result<noa_ipc::Client, String> {
        let scopes = requested_discovery_scopes();
        let connected = match self {
            Self::Address { endpoint, token } => {
                noa_ipc::Client::connect(&endpoint.control_url(), token, scopes)
            }
            Self::Device(lease) => match lease.access_if_up() {
                Some(access) => access.connect(scopes),
                None => return Err(link_problem(lease)),
            },
        };
        connected.map_err(|error| self.problem("Remote connection", &error))
    }

    fn problem(&self, doing: &str, error: &noa_ipc::ClientError) -> String {
        match self {
            Self::Address { .. } => format!("{doing} failed: {error}"),
            Self::Device(_) => format!("{doing} failed: {}.", client_problem(error)),
        }
    }
}

fn client_problem(error: &noa_ipc::ClientError) -> Cow<'static, str> {
    use noa_ipc::ClientError;
    let problem = match error {
        ClientError::AttachHeld { holder, .. } => {
            let holder = holder.as_deref().map(str::parse::<DeviceName>);
            return match holder {
                Some(Ok(holder)) => format!("{holder} has the pane").into(),
                Some(Err(_)) | None => "another device has the pane".into(),
            };
        }
        ClientError::Timeout(_) => "the device did not answer in time",
        ClientError::Rpc { .. } | ClientError::LastPane | ClientError::ProgramsRunning { .. } => {
            "the device refused it"
        }
        ClientError::Protocol(_) | ClientError::MessageTooBig(_) => {
            "the device answered in a way that this Noa does not understand"
        }
        ClientError::StaleRevision { .. } => "the windows of the device changed meanwhile",
        ClientError::TooManyConnections(_) => "the device has too many connections open",
        ClientError::AttachTakenOver => "another device took the pane over",
        ClientError::InvalidInput(_)
        | ClientError::Transport(_)
        | ClientError::HandshakeDropped(_)
        | ClientError::AttachHandshakeFailure
        | ClientError::Closed(_) => "the connection was lost",
    };
    problem.into()
}

fn link_problem(lease: &DeviceLease) -> String {
    let problem = lease.problem().unwrap_or_else(|| "connecting".to_owned());
    format!("{}: {problem}", lease.name())
}

impl RemoteUiSession {
    fn new(window_id: WindowId, phase: RemoteUiPhase) -> Self {
        Self {
            window_id,
            phase,
            opened_at: Instant::now(),
        }
    }

    pub(super) fn devices(window_id: WindowId, devices: RemoteDevices) -> Self {
        Self::new(window_id, RemoteUiPhase::HostDevices(Box::new(devices)))
    }

    pub(super) fn devices_mut(&mut self) -> Option<&mut RemoteDevices> {
        match &mut self.phase {
            RemoteUiPhase::HostDevices(devices) => Some(devices),
            _ => None,
        }
    }

    fn endpoint_input(window_id: WindowId, buffer: String, error: Option<String>) -> Self {
        Self {
            window_id,
            phase: RemoteUiPhase::EndpointInput {
                buffer,
                validation_error: error,
            },
            opened_at: Instant::now(),
        }
    }

    pub(super) fn loading(window_id: WindowId, request_id: u64, message: String) -> Self {
        Self {
            window_id,
            phase: RemoteUiPhase::Loading {
                request_id,
                message,
            },
            opened_at: Instant::now(),
        }
    }

    fn error(window_id: WindowId, message: impl Into<String>) -> Self {
        Self {
            window_id,
            phase: RemoteUiPhase::Error {
                message: message.into(),
            },
            opened_at: Instant::now(),
        }
    }

    fn request_id(&self) -> Option<u64> {
        match self.phase {
            RemoteUiPhase::Loading { request_id, .. } => Some(request_id),
            _ => None,
        }
    }

    pub(super) fn is_loading(&self) -> bool {
        matches!(self.phase, RemoteUiPhase::Loading { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RemotePickerChoice {
    ExistingPane {
        pane_id: u64,
        cached_title: Option<String>,
    },
    CreateNewTab,
    CreateSplit {
        pane_id: u64,
    },
    OpenWindows(WindowChoice),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RemotePickerItem {
    label: String,
    hint: Option<String>,
    disabled_reason: Option<String>,
    choice: RemotePickerChoice,
}

impl RemotePickerItem {
    fn enabled(&self) -> bool {
        self.disabled_reason.is_none()
    }

    fn display_label(&self) -> String {
        match self.disabled_reason.as_deref() {
            Some(reason) => format!("{} — Disabled: {reason}", self.label),
            None => self.label.clone(),
        }
    }
}

struct RemotePicker {
    items: Vec<RemotePickerItem>,
    selected: usize,
    panel_count: usize,
}

impl RemotePicker {
    fn new(mut panels: Vec<noa_ipc::Panel>, granted: noa_ipc::ScopeSet) -> Self {
        panels.sort_by_key(|panel| (panel.window_group_id.0, panel.window_id.0, panel.pane_id.0));
        let panel_count = panels.len();
        let attach_granted = granted.contains(noa_ipc::Scope::Attach);
        let control_granted = granted.contains(noa_ipc::Scope::Control);
        let attach_disabled =
            (!attach_granted).then(|| "Attach scope was not granted.".to_string());

        let mut items = panels
            .iter()
            .map(|panel| RemotePickerItem {
                label: panel_label(panel),
                hint: Some(format!("Pane {}", panel.pane_id.0)),
                disabled_reason: attach_disabled.clone().or_else(|| {
                    (!panel.attachable)
                        .then(|| "This pane does not expose a raw attach endpoint.".to_string())
                }),
                choice: RemotePickerChoice::ExistingPane {
                    pane_id: panel.pane_id.0,
                    cached_title: nonempty(panel.name.as_str()).map(str::to_string),
                },
            })
            .collect::<Vec<_>>();

        items.push(RemotePickerItem {
            label: "Create New Tab".to_string(),
            hint: None,
            disabled_reason: creation_disabled_reason(attach_granted, control_granted, true),
            choice: RemotePickerChoice::CreateNewTab,
        });
        items.push(RemotePickerItem {
            label: "Create Split".to_string(),
            hint: panels
                .first()
                .map(|panel| format!("From Pane {}", panel.pane_id.0)),
            disabled_reason: creation_disabled_reason(
                attach_granted,
                control_granted,
                panel_count > 0,
            ),
            choice: RemotePickerChoice::CreateSplit {
                pane_id: panels.first().map(|panel| panel.pane_id.0).unwrap_or(0),
            },
        });

        let selected = items
            .iter()
            .position(RemotePickerItem::enabled)
            .unwrap_or(0);
        Self {
            items,
            selected,
            panel_count,
        }
    }

    fn offer_windows(&mut self, windows: &[WindowLayout]) {
        let nothing_open = windows
            .is_empty()
            .then(|| "No window is open there.".to_owned());
        let all = RemotePickerItem {
            label: "Open All Windows".to_owned(),
            hint: Some(counted(windows.len(), "window")),
            disabled_reason: nothing_open,
            choice: RemotePickerChoice::OpenWindows(WindowChoice::All),
        };
        let each = windows.iter().map(|window| RemotePickerItem {
            label: format!("Window: {}", window_name(window)),
            hint: Some(counted(
                window
                    .tabs
                    .iter()
                    .map(tab_panes)
                    .map(|panes| panes.len())
                    .sum(),
                "pane",
            )),
            disabled_reason: None,
            choice: RemotePickerChoice::OpenWindows(WindowChoice::One(window.window_group_id.0)),
        });
        self.items.splice(0..0, std::iter::once(all).chain(each));
        self.selected = self
            .items
            .iter()
            .position(RemotePickerItem::enabled)
            .unwrap_or(0);
    }

    fn move_up(&mut self) {
        if let Some(index) = self.items[..self.selected]
            .iter()
            .rposition(RemotePickerItem::enabled)
        {
            self.selected = index;
        }
    }

    fn move_down(&mut self) {
        let from = self.selected.saturating_add(1);
        if let Some(offset) = self
            .items
            .get(from..)
            .and_then(|items| items.iter().position(RemotePickerItem::enabled))
        {
            self.selected = from + offset;
        }
    }

    fn selected_choice(&self) -> Option<RemotePickerChoice> {
        self.items
            .get(self.selected)
            .filter(|item| item.enabled())
            .map(|item| item.choice.clone())
    }
}

fn counted(count: usize, what: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {what}{plural}")
}

fn window_name(window: &WindowLayout) -> String {
    let title = |tab: &TabLayout| -> String {
        tab.title
            .chars()
            .filter(|char| !char.is_control())
            .collect()
    };
    let first = window.tabs.first().map(title);
    let first = first.as_deref().and_then(nonempty).unwrap_or("Untitled");
    match window.tabs.len() {
        0 | 1 => first.to_owned(),
        tabs => format!("{first} and {}", counted(tabs - 1, "more tab")),
    }
}

fn creation_disabled_reason(
    attach_granted: bool,
    control_granted: bool,
    has_target: bool,
) -> Option<String> {
    if !attach_granted {
        Some("Attach scope was not granted.".to_string())
    } else if !control_granted {
        Some("Control scope was not granted.".to_string())
    } else if !has_target {
        Some("No remote pane is available to split.".to_string())
    } else {
        None
    }
}

fn panel_label(panel: &noa_ipc::Panel) -> String {
    let name = nonempty(panel.name.as_str()).unwrap_or("Untitled");
    let cwd = nonempty(panel.cwd.as_str()).unwrap_or("Unknown directory");
    format!("{name} — {cwd}")
}

fn nonempty(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

enum RemoteStartGate {
    MissingToken,
    EndpointInput { seed: String, error: Option<String> },
    Warn(crate::remote_attach::RemoteEndpoint),
    Start(crate::remote_attach::RemoteEndpoint),
}

fn remote_start_gate(endpoint: Option<&str>, token: Option<&str>) -> RemoteStartGate {
    if token.and_then(nonempty).is_none() {
        return RemoteStartGate::MissingToken;
    }
    let Some(endpoint) = endpoint.and_then(nonempty) else {
        return RemoteStartGate::EndpointInput {
            seed: String::new(),
            error: None,
        };
    };
    match crate::remote_attach::RemoteEndpoint::parse(endpoint) {
        Ok(endpoint) if endpoint.requires_unencrypted_warning() => RemoteStartGate::Warn(endpoint),
        Ok(endpoint) => RemoteStartGate::Start(endpoint),
        Err(error) => RemoteStartGate::EndpointInput {
            seed: endpoint.to_string(),
            error: Some(error.to_string()),
        },
    }
}

fn warning_worker_endpoint(
    confirmed: bool,
    endpoint: crate::remote_attach::RemoteEndpoint,
) -> Option<crate::remote_attach::RemoteEndpoint> {
    confirmed.then_some(endpoint)
}

fn retry_disabled_reason(state: &crate::remote_attach::RemoteAttachState) -> Option<&'static str> {
    match state {
        crate::remote_attach::RemoteAttachState::Detached => None,
        crate::remote_attach::RemoteAttachState::Connected => {
            Some("Remote pane is already connected.")
        }
        crate::remote_attach::RemoteAttachState::Reconnecting { .. } => {
            Some("Remote reconnect is already in progress.")
        }
        crate::remote_attach::RemoteAttachState::Held(_) => {
            Some("Press a key in the pane to take it over.")
        }
    }
}

fn unconnected_pane(
    id: PaneId,
    state: &crate::remote_attach::RemoteAttachState,
    problem: impl FnOnce() -> Option<String>,
) -> Option<UnconnectedPane> {
    let reconnecting = match state {
        crate::remote_attach::RemoteAttachState::Connected
        | crate::remote_attach::RemoteAttachState::Held(_) => return None,
        crate::remote_attach::RemoteAttachState::Detached => None,
        crate::remote_attach::RemoteAttachState::Reconnecting { .. } => {
            Some(problem().unwrap_or_else(|| "connecting".to_owned()))
        }
    };
    Some(UnconnectedPane { id, reconnecting })
}

enum RemoteRetryGate {
    Disabled(&'static str),
    MissingToken,
    ChooseAgain,
    InvalidEndpoint(String),
    Warn(crate::remote_attach::RemoteEndpoint),
    Start(RemotePlace),
}

fn remote_retry_gate(
    state: &crate::remote_attach::RemoteAttachState,
    endpoint: &str,
    server_instance: Option<&str>,
    token: Option<&str>,
) -> RemoteRetryGate {
    if let Some(reason) = retry_disabled_reason(state) {
        return RemoteRetryGate::Disabled(reason);
    }
    match RemotePlace::parse(endpoint) {
        Ok(RemotePlace::Device(_)) if server_instance.is_none() => RemoteRetryGate::ChooseAgain,
        Ok(place @ RemotePlace::Device(_)) => RemoteRetryGate::Start(place),
        _ if token.and_then(nonempty).is_none() => RemoteRetryGate::MissingToken,
        Ok(RemotePlace::Address(endpoint)) if endpoint.requires_unencrypted_warning() => {
            RemoteRetryGate::Warn(endpoint)
        }
        Ok(place) => RemoteRetryGate::Start(place),
        Err(error) => RemoteRetryGate::InvalidEndpoint(error.to_string()),
    }
}

fn remote_target(
    place: RemotePlace,
    remote_pane_id: u64,
    token: Option<&str>,
    links: &DeviceLinks,
) -> Result<RemoteTarget, String> {
    match place {
        RemotePlace::Address(endpoint) => {
            let token = token
                .and_then(|token| RemoteToken::new(token.to_string()).ok())
                .ok_or(MISSING_TOKEN_MESSAGE)?;
            Ok(RemoteConnectionCredentials::new(endpoint, token, remote_pane_id).into())
        }
        RemotePlace::Device(device) => {
            let link = links
                .get(&device)
                .ok_or_else(|| format!("There is no link to device {device}."))?;
            Ok(RemoteTarget::Device {
                link: Arc::clone(link),
                device,
                pane_id: remote_pane_id,
            })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadBecause {
    Asked,
    ServerRestarted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ListOrigin {
    server_instance: String,
    because: ReadBecause,
}

impl ListOrigin {
    fn heading(&self, panel_count: usize) -> &'static str {
        match (self.because, panel_count) {
            (ReadBecause::Asked, 0) => "No remote panes found — create one below",
            (ReadBecause::Asked, _) => "Select a remote pane",
            (ReadBecause::ServerRestarted, 0) => {
                "Noa restarted there, nothing attached. Create one"
            }
            (ReadBecause::ServerRestarted, _) => {
                "Noa restarted there, nothing attached. Select again"
            }
        }
    }
}

struct RemoteDiscovery {
    origin: ListOrigin,
    panels: Vec<noa_ipc::Panel>,
    windows: Option<Vec<WindowLayout>>,
    granted: noa_ipc::ScopeSet,
}

fn list_windows(client: &mut noa_ipc::Client, access: &RemoteAccess) -> Option<Vec<WindowLayout>> {
    let shares_windows = matches!(access, RemoteAccess::Device(_))
        && client.granted_scopes().contains(noa_ipc::Scope::Read)
        && client.has_capability(noa_ipc::CAPABILITY_REMOTE_WINDOWS_V1);
    if !shares_windows {
        return None;
    }
    client
        .list_windows()
        .inspect_err(|error| {
            log::warn!("{}", access.problem("Remote window discovery", error));
        })
        .ok()
}

fn discover(
    client: &mut noa_ipc::Client,
    access: &RemoteAccess,
    because: ReadBecause,
) -> Result<RemoteWorkerPayload, String> {
    let granted = client.granted_scopes();
    // `control + attach` is sufficient for Create New Tab.
    // A server may legitimately grant that subset without
    // `read`; only existing-pane discovery depends on read.
    let panels = if granted.contains(noa_ipc::Scope::Read) {
        client
            .list_panels()
            .map_err(|error| access.problem("Remote pane discovery", &error))?
    } else {
        Vec::new()
    };
    let windows = list_windows(client, access);
    Ok(RemoteWorkerPayload::Discovery(RemoteDiscovery {
        origin: ListOrigin {
            server_instance: client.server_instance_id().to_owned(),
            because,
        },
        panels,
        windows,
        granted,
    }))
}

fn create_pane(
    access: &RemoteAccess,
    listed_by: &str,
    choice: RemotePickerChoice,
) -> Result<RemoteWorkerPayload, String> {
    let mut client = access.connect()?;
    if is_another_instance(listed_by, client.server_instance_id()) {
        return discover(&mut client, access, ReadBecause::ServerRestarted);
    }
    if !client.granted_scopes().contains(noa_ipc::Scope::Attach) {
        return Err("Attach scope was not granted.".to_string());
    }
    if !client.granted_scopes().contains(noa_ipc::Scope::Control) {
        return Err("Control scope was not granted.".to_string());
    }
    let pane_id = match choice {
        RemotePickerChoice::CreateNewTab => client.new_tab(None),
        RemotePickerChoice::CreateSplit { pane_id } => {
            client.split(pane_id, noa_ipc::SplitDirection::Vertical)
        }
        RemotePickerChoice::ExistingPane { .. } | RemotePickerChoice::OpenWindows(_) => {
            unreachable!()
        }
    }
    .map_err(|error| access.problem("Remote pane creation", &error))?;
    Ok(RemoteWorkerPayload::PaneReady {
        pane_id,
        cached_title: None,
        cleanup_client: Box::new(client),
    })
}

enum RemoteWorkerPayload {
    Discovery(RemoteDiscovery),
    PaneReady {
        pane_id: u64,
        cached_title: Option<String>,
        cleanup_client: Box<noa_ipc::Client>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteSurfaceLaunchOutcome {
    LocalSurfaceReady,
    FailedBeforeSurface,
}

impl RemoteSurfaceLaunchOutcome {
    fn requires_created_pane_cleanup(self) -> bool {
        matches!(self, Self::FailedBeforeSurface)
    }
}

pub(super) struct RemoteWorkerResult {
    window_id: WindowId,
    source: RemoteSource,
    outcome: Result<RemoteWorkerPayload, String>,
}

fn publish_pending_result<T>(
    pending: &Mutex<HashMap<u64, T>>,
    request_id: u64,
    result: T,
    notify: impl FnOnce() -> bool,
) -> Option<T> {
    pending.lock().insert(request_id, result);
    if notify() {
        None
    } else {
        pending.lock().remove(&request_id)
    }
}

fn cleanup_remote_worker_result(result: RemoteWorkerResult) {
    if let Ok(RemoteWorkerPayload::PaneReady {
        pane_id,
        mut cleanup_client,
        ..
    }) = result.outcome
    {
        let _ = cleanup_client.close_pane(pane_id);
    }
}

fn join_workers_and_drain_pending<T>(
    workers: &mut Vec<std::thread::JoinHandle<()>>,
    pending: &Mutex<HashMap<u64, T>>,
    mut cleanup: impl FnMut(T),
) {
    for worker in workers.drain(..) {
        if let Err(error) = worker.join() {
            log::warn!("remote worker panicked during shutdown: {error:?}");
        }
    }
    for result in std::mem::take(&mut *pending.lock()).into_values() {
        cleanup(result);
    }
}

fn requested_discovery_scopes() -> noa_ipc::ScopeSet {
    noa_ipc::ScopeSet::from_strings(["read", "control", "attach"])
}

impl App {
    fn track_remote_worker(&mut self, worker: std::thread::JoinHandle<()>) {
        let mut running = Vec::with_capacity(self.remote_workers.len() + 1);
        for existing in self.remote_workers.drain(..) {
            if existing.is_finished() {
                if let Err(error) = existing.join() {
                    log::warn!("remote worker panicked: {error:?}");
                }
            } else {
                running.push(existing);
            }
        }
        running.push(worker);
        self.remote_workers = running;
    }

    fn schedule_remote_pane_cleanup(&mut self, mut client: Box<noa_ipc::Client>, pane_id: u64) {
        match std::thread::Builder::new()
            .name("noa-remote-cleanup".to_string())
            .spawn(move || {
                let _ = client.close_pane(pane_id);
            }) {
            Ok(worker) => self.track_remote_worker(worker),
            Err(error) => log::warn!("failed to start remote pane cleanup worker: {error}"),
        }
    }

    fn schedule_remote_worker_result_cleanup(&mut self, result: RemoteWorkerResult) {
        if let Ok(RemoteWorkerPayload::PaneReady {
            pane_id,
            cleanup_client,
            ..
        }) = result.outcome
        {
            self.schedule_remote_pane_cleanup(cleanup_client, pane_id);
        }
    }

    pub(super) fn shutdown_remote_requests(&mut self) {
        join_workers_and_drain_pending(
            &mut self.remote_workers,
            self.remote_pending.as_ref(),
            cleanup_remote_worker_result,
        );
    }

    pub(in crate::app) fn begin_attach_remote(&mut self) {
        let Some(window_id) = self.focused else {
            return;
        };
        if self.confirm_dialog.is_some() || self.active_overlay(window_id) != ActiveOverlay::None {
            return;
        }
        if self.remote_viewer.is_configured() {
            self.open_device_menu(window_id);
        } else if let Some((pane_id, state)) = self.focused_remote_pane(window_id) {
            self.show_remote_ui(
                window_id,
                RemoteUiPhase::Retry {
                    pane_id,
                    disabled_reason: retry_disabled_reason(&state).map(str::to_string),
                },
            );
        } else {
            self.begin_attach_by_address(window_id);
        }
    }

    fn focused_remote_pane(
        &self,
        window_id: WindowId,
    ) -> Option<(PaneId, crate::remote_attach::RemoteAttachState)> {
        let window = self.windows.get(&window_id)?;
        match &window.focused_surface()?.transport {
            SurfaceTransport::Remote(remote) => {
                Some((window.focused_pane, remote.state.lock().clone()))
            }
            SurfaceTransport::Local(_) => None,
        }
    }

    fn focused_unconnected_pane(&self, window_id: WindowId) -> Option<UnconnectedPane> {
        let (id, state) = self.focused_remote_pane(window_id)?;
        let problem = || {
            let surface = self.windows.get(&window_id)?.focused_surface()?;
            let SurfaceTransport::Remote(remote) = &surface.transport else {
                return None;
            };
            self.remote_viewer.problem(&remote.identity.device()?)
        };
        unconnected_pane(id, &state, problem)
    }

    fn open_device_menu(&mut self, window_id: WindowId) {
        let list = self.list_devices();
        let mut menu = DeviceMenu::new(&list, self.config.client_remote.clone());
        menu.show_pane(self.focused_unconnected_pane(window_id), &list);
        self.show_remote_ui(window_id, RemoteUiPhase::Devices(menu));
    }

    fn show_remote_ui(&mut self, window_id: WindowId, phase: RemoteUiPhase) {
        self.remote_ui = Some(RemoteUiSession::new(window_id, phase));
        self.request_window_redraw(window_id);
    }

    pub(in crate::app) fn on_remote_viewer_event(&mut self, event: RemoteViewerEvent) {
        let event = match event {
            RemoteViewerEvent::LinkReady(uri) => return link_open::open_uri(&uri),
            RemoteViewerEvent::LinkFailed(why) => return self.show_error_toast(why),
            event => event,
        };
        let Some(window_id) = self.remote_ui.as_ref().map(|session| session.window_id) else {
            return;
        };
        let pane = self.focused_unconnected_pane(window_id);
        let Some(session) = &mut self.remote_ui else {
            return;
        };
        match (event, &mut session.phase) {
            (RemoteViewerEvent::ApprovalFailed(error), RemoteUiPhase::Devices(_)) => {
                self.remote_ui = Some(RemoteUiSession::error(window_id, error));
            }
            (RemoteViewerEvent::Changed, RemoteUiPhase::Devices(menu)) => {
                menu.show_pane(pane, &self.remote_viewer.known_list());
            }
            (RemoteViewerEvent::Changed, RemoteUiPhase::Linking(lease)) => {
                if lease.problem().is_none() {
                    let source = RemoteSource::Device(Arc::clone(lease));
                    self.start_remote_discovery(window_id, source);
                }
            }
            _ => return,
        }
        self.request_window_redraw(window_id);
    }

    fn open_device(&mut self, window_id: WindowId, name: &DeviceName) {
        let Some(lease) = self.lease_device(name) else {
            self.remote_ui = Some(RemoteUiSession::error(window_id, MISSING_HUB_MESSAGE));
            self.request_window_redraw(window_id);
            return;
        };
        if lease.problem().is_none() {
            self.start_remote_discovery(window_id, RemoteSource::Device(lease));
        } else {
            self.show_remote_ui(window_id, RemoteUiPhase::Linking(lease));
        }
    }

    fn handle_device_menu_key(&mut self, window_id: WindowId, event: &KeyEvent) {
        let Some(RemoteUiPhase::Devices(menu)) =
            self.remote_ui.as_mut().map(|session| &mut session.phase)
        else {
            return;
        };
        match &event.logical_key {
            Key::Named(NamedKey::ArrowUp) => menu.move_up(),
            Key::Named(NamedKey::ArrowDown) => menu.move_down(),
            Key::Named(NamedKey::Enter) => match menu.choice() {
                Some(DeviceChoice::Retry(pane_id)) => self.retry_remote_pane(window_id, pane_id),
                Some(DeviceChoice::Open(name)) => self.open_device(window_id, &name),
                Some(DeviceChoice::Approve(approval)) => {
                    self.show_remote_ui(window_id, RemoteUiPhase::Approval(approval));
                }
                Some(DeviceChoice::Address) => {
                    self.remote_ui = None;
                    self.begin_attach_by_address(window_id);
                }
                None => {}
            },
            _ => return,
        }
        self.request_window_redraw(window_id);
    }

    pub(in crate::app) fn approval_area(&self, window_id: WindowId) -> Option<PaneRectApp> {
        let session = self.remote_ui.as_ref()?;
        (session.window_id == window_id && matches!(session.phase, RemoteUiPhase::Approval(_)))
            .then(|| self.window_pane_bounds(window_id))
    }

    fn shows_whole_fingerprint(&self, window_id: WindowId, approval: &Approval) -> bool {
        let Some(window) = self.windows.get(&window_id) else {
            return false;
        };
        let area = self.window_pane_bounds(window_id);
        let card = approval.snapshot();
        let fingerprint = approval.fingerprint.to_string();
        #[cfg(target_os = "macos")]
        {
            use crate::macos_overlay::{PaneRectPt, palette_shows_whole};
            let scale = window.window.scale_factor();
            let area = PaneRectPt::from_px(area.x, area.y, area.w, area.h, scale);
            palette_shows_whole(area, &card, &fingerprint)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let Some(gpu) = &self.gpu else {
                return false;
            };
            let metrics = gpu.fonts.get(window.font_px).metrics();
            let grid = grid_size_for_pane_rect(area, metrics, self.padding);
            noa_render::command_palette_layout(&card, grid.cols, grid.rows).is_some_and(|layout| {
                layout.shown == card.rows.len() && usize::from(layout.inner) >= fingerprint.len()
            })
        }
    }

    fn handle_approval_key(&mut self, window_id: WindowId, event: &KeyEvent) {
        let is_legible = match self.remote_ui.as_ref().map(|session| &session.phase) {
            Some(RemoteUiPhase::Approval(approval)) => {
                self.shows_whole_fingerprint(window_id, approval)
            }
            _ => return,
        };
        let Some(RemoteUiPhase::Approval(approval)) =
            self.remote_ui.as_mut().map(|session| &mut session.phase)
        else {
            return;
        };
        match &event.logical_key {
            Key::Named(NamedKey::ArrowUp) => approval.choose(false),
            Key::Named(NamedKey::ArrowDown) => approval.choose(is_legible),
            Key::Named(NamedKey::Enter) => {
                if approval.approves() && is_legible {
                    let (name, fingerprint) = (approval.name.clone(), approval.fingerprint.clone());
                    self.remote_viewer.approve(name, fingerprint);
                }
                self.open_device_menu(window_id);
            }
            _ => return,
        }
        self.request_window_redraw(window_id);
    }

    fn begin_attach_by_address(&mut self, window_id: WindowId) {
        match remote_start_gate(
            self.config.client_remote.as_deref(),
            self.config.client_token.as_deref(),
        ) {
            RemoteStartGate::MissingToken => {
                self.remote_ui = Some(RemoteUiSession::error(window_id, MISSING_TOKEN_MESSAGE));
                self.request_window_redraw(window_id);
            }
            RemoteStartGate::EndpointInput { seed, error } => {
                self.remote_ui = Some(RemoteUiSession::endpoint_input(window_id, seed, error));
                self.request_window_redraw(window_id);
            }
            RemoteStartGate::Warn(endpoint) => self.open_remote_warning(window_id, endpoint),
            RemoteStartGate::Start(endpoint) => {
                self.start_remote_discovery(window_id, RemoteSource::Address(endpoint));
            }
        }
    }

    fn open_remote_warning(
        &mut self,
        window_id: WindowId,
        endpoint: crate::remote_attach::RemoteEndpoint,
    ) {
        self.remote_ui = None;
        self.open_confirm_dialog(
            window_id,
            remote_warning_message(&endpoint),
            ConfirmAction::AttachRemote {
                window_id,
                endpoint,
            },
        );
    }

    fn open_detached_remote_retry_warning(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        endpoint: crate::remote_attach::RemoteEndpoint,
    ) {
        self.remote_ui = None;
        self.open_confirm_dialog(
            window_id,
            remote_warning_message(&endpoint),
            ConfirmAction::RetryDetachedRemote {
                window_id,
                pane_id,
                endpoint,
            },
        );
    }

    pub(in crate::app) fn confirm_remote_warning(
        &mut self,
        window_id: WindowId,
        endpoint: crate::remote_attach::RemoteEndpoint,
    ) {
        if let Some(endpoint) = warning_worker_endpoint(true, endpoint) {
            self.start_remote_discovery(window_id, RemoteSource::Address(endpoint));
        }
    }

    pub(in crate::app) fn confirm_detached_remote_retry(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        endpoint: crate::remote_attach::RemoteEndpoint,
    ) {
        if let Some(endpoint) = warning_worker_endpoint(true, endpoint) {
            self.start_detached_remote_connection(
                window_id,
                pane_id,
                RemotePlace::Address(endpoint),
            );
        }
    }

    fn start_remote_discovery(&mut self, window_id: WindowId, source: RemoteSource) {
        self.read_remote_list(window_id, source, ReadBecause::Asked);
    }

    pub(in crate::app) fn read_the_remote_list_again(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        pane_id: PaneId,
    ) {
        let Some(window_id) = self.resolve_pane_window(window_id, pane_id) else {
            return;
        };
        if self.mirror_device(window_id).is_some() {
            return;
        }
        let Some(window) = self.windows.get(&window_id) else {
            return;
        };
        let Some(surface) = window.surfaces.get(&pane_id) else {
            return;
        };
        let SurfaceTransport::Remote(remote) = &surface.transport else {
            return;
        };
        let place = RemotePlace::parse(&remote.identity.endpoint);
        write_remote_status(
            &surface.terminal,
            "Noa restarted there. Nothing is attached.",
        );
        let is_last_pane = self.window_order == [window_id] && window.pane_count() <= 1;
        let closes = old_row_closes(
            is_last_pane,
            &window.floats,
            &self.stowed_orphans(window_id, None),
        );
        let source = match place {
            Ok(RemotePlace::Address(endpoint)) => Some(RemoteSource::Address(endpoint)),
            Ok(RemotePlace::Device(name)) => self.lease_device(&name).map(RemoteSource::Device),
            Err(_) => None,
        };
        let Some(source) = source else {
            return;
        };
        if closes {
            self.close_pane_after_pty_exit(event_loop, window_id, pane_id);
        }
        let Some(window_id) = self.focused.filter(|id| self.windows.contains_key(id)) else {
            return;
        };
        if self.remote_ui.is_some()
            || self.confirm_dialog.is_some()
            || self.active_overlay(window_id) != ActiveOverlay::None
        {
            let label = source.label();
            self.show_error_toast(format!("Noa restarted on {label}. Nothing is attached."));
            return;
        }
        self.read_remote_list(window_id, source, ReadBecause::ServerRestarted);
    }

    fn read_remote_list(
        &mut self,
        window_id: WindowId,
        source: RemoteSource,
        because: ReadBecause,
    ) {
        let access = match source.access(self.config.client_token.as_deref()) {
            Ok(access) => access,
            Err(message) => {
                self.remote_ui = Some(RemoteUiSession::error(window_id, message));
                self.request_window_redraw(window_id);
                return;
            }
        };
        let request_id = self.next_remote_request_id();
        self.remote_ui = Some(RemoteUiSession::loading(
            window_id,
            request_id,
            format!("Connecting to {}…", source.label()),
        ));
        self.request_window_redraw(window_id);

        let pending = Arc::clone(&self.remote_pending);
        let proxy = self.proxy.clone();
        let spawn = std::thread::Builder::new()
            .name("noa-remote-discovery".to_string())
            .spawn(move || {
                let outcome = access
                    .connect()
                    .and_then(|mut client| discover(&mut client, &access, because));
                let unpublished = publish_pending_result(
                    pending.as_ref(),
                    request_id,
                    RemoteWorkerResult {
                        window_id,
                        source,
                        outcome,
                    },
                    || {
                        proxy
                            .send_event(UserEvent::RemoteRequestCompleted { request_id })
                            .is_ok()
                    },
                );
                if let Some(result) = unpublished {
                    cleanup_remote_worker_result(result);
                }
            });
        match spawn {
            Ok(worker) => self.track_remote_worker(worker),
            Err(error) => {
                self.remote_ui = Some(RemoteUiSession::error(
                    window_id,
                    format!("Unable to start remote discovery: {error}"),
                ));
                self.request_window_redraw(window_id);
            }
        }
    }

    fn start_remote_create(
        &mut self,
        window_id: WindowId,
        source: RemoteSource,
        listed_by: String,
        choice: RemotePickerChoice,
    ) {
        let access = match source.access(self.config.client_token.as_deref()) {
            Ok(access) => access,
            Err(message) => {
                self.remote_ui = Some(RemoteUiSession::error(window_id, message));
                self.request_window_redraw(window_id);
                return;
            }
        };
        let request_id = self.next_remote_request_id();
        let label = match choice {
            RemotePickerChoice::CreateNewTab => "Creating remote tab…",
            RemotePickerChoice::CreateSplit { .. } => "Creating remote split…",
            RemotePickerChoice::ExistingPane { .. } | RemotePickerChoice::OpenWindows(_) => return,
        };
        self.remote_ui = Some(RemoteUiSession::loading(
            window_id,
            request_id,
            label.to_string(),
        ));
        self.request_window_redraw(window_id);

        let pending = Arc::clone(&self.remote_pending);
        let proxy = self.proxy.clone();
        let spawn = std::thread::Builder::new()
            .name("noa-remote-create".to_string())
            .spawn(move || {
                let outcome = create_pane(&access, &listed_by, choice);
                let unpublished = publish_pending_result(
                    pending.as_ref(),
                    request_id,
                    RemoteWorkerResult {
                        window_id,
                        source,
                        outcome,
                    },
                    || {
                        proxy
                            .send_event(UserEvent::RemoteRequestCompleted { request_id })
                            .is_ok()
                    },
                );
                if let Some(result) = unpublished {
                    cleanup_remote_worker_result(result);
                }
            });
        match spawn {
            Ok(worker) => self.track_remote_worker(worker),
            Err(error) => {
                self.remote_ui = Some(RemoteUiSession::error(
                    window_id,
                    format!("Unable to start remote pane creation: {error}"),
                ));
                self.request_window_redraw(window_id);
            }
        }
    }

    fn next_remote_request_id(&self) -> u64 {
        self.remote_next_request
            .fetch_add(1, Ordering::Relaxed)
            .max(1)
    }

    pub(in crate::app) fn handle_remote_request_completed(
        &mut self,
        event_loop: &ActiveEventLoop,
        request_id: u64,
    ) {
        let Some(result) = self.remote_pending.lock().remove(&request_id) else {
            return;
        };
        let current = self.remote_ui.as_ref().is_some_and(|session| {
            session.window_id == result.window_id && session.request_id() == Some(request_id)
        });
        if !current || !self.windows.contains_key(&result.window_id) {
            self.schedule_remote_worker_result_cleanup(result);
            return;
        }

        match result.outcome {
            Ok(RemoteWorkerPayload::Discovery(discovery)) => {
                if !discovery.granted.contains(noa_ipc::Scope::Attach) {
                    self.remote_ui = Some(RemoteUiSession::error(
                        result.window_id,
                        "Attach scope was not granted.",
                    ));
                } else {
                    let mut picker = RemotePicker::new(discovery.panels, discovery.granted);
                    if let Some(windows) = &discovery.windows {
                        picker.offer_windows(windows);
                    }
                    self.remote_ui = Some(RemoteUiSession {
                        window_id: result.window_id,
                        phase: RemoteUiPhase::Picker {
                            source: result.source,
                            list: discovery.origin,
                            picker,
                        },
                        opened_at: Instant::now(),
                    });
                }
                self.request_window_redraw(result.window_id);
            }
            Ok(RemoteWorkerPayload::PaneReady {
                pane_id,
                cached_title,
                cleanup_client,
            }) => {
                let outcome = self.launch_remote_surface(
                    event_loop,
                    result.window_id,
                    result.source,
                    cleanup_client.server_instance_id().to_owned(),
                    pane_id,
                    cached_title,
                );
                if outcome.requires_created_pane_cleanup() {
                    self.schedule_remote_pane_cleanup(cleanup_client, pane_id);
                }
            }
            Err(message) => {
                self.remote_ui = Some(RemoteUiSession::error(result.window_id, message));
                self.request_window_redraw(result.window_id);
            }
        }
    }

    /// Pane-dnd P2-3 (review round 9): dismiss the `Attach Remote` retry UI
    /// when it references the moved `(window_id, pane_id)`. `RemoteUiPhase::
    /// Retry` and a `Devices` menu with a row for the pane pin it, and their
    /// Enter (`retry_remote_pane`) re-resolves that pane under `session.
    /// window_id`; after a cross-tab move the pane no longer lives there, so
    /// Enter would error "Remote pane is no longer available" (source tab
    /// survives) or the overlay would dangle on a closed window (source tab
    /// closed). Mirrors the Esc dismiss path (`remote_ui = None` + redraw),
    /// matching how [`App::move_pane_to_tab_at`] already tears down the confirm
    /// dialog, sidebar rename, and send-selection picker. `Loading`/`Picker`/
    /// `EndpointInput`/`Error` never hold the moved pane, so they are left
    /// untouched — a `Loading` session in particular must stay owned until its
    /// worker result is reconciled (see the Esc guard in `handle_remote_ui_key`).
    /// Remote panes *can* be moved even though their notifier isn't re-pointed
    /// (`move_pane_to_tab_at`'s P1-2 note: receiver-side re-resolution covers
    /// their events), so this teardown genuinely fires for them.
    pub(super) fn dismiss_remote_ui_for_moved_pane(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
    ) {
        let references = self.remote_ui.as_ref().is_some_and(|session| {
            session.window_id == window_id
                && match &session.phase {
                    RemoteUiPhase::Retry {
                        pane_id: retry_pane,
                        ..
                    } => *retry_pane == pane_id,
                    RemoteUiPhase::Devices(menu) => menu.is_about(pane_id),
                    _ => false,
                }
        });
        if references {
            self.remote_ui = None;
            self.request_window_redraw(window_id);
        }
    }

    pub(in crate::app) fn handle_remote_ui_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: &KeyEvent,
    ) {
        if self.handle_remote_devices_key(window_id, event) {
            return;
        }
        if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
            // Once a worker may have issued `noa.newTab`/`noa.split`, UI-only
            // cancellation can orphan the newly created remote process. Keep
            // every loading operation owned until its result is reconciled.
            if self.remote_ui.as_ref().is_some_and(|session| {
                session.window_id == window_id
                    && matches!(session.phase, RemoteUiPhase::Loading { .. })
            }) {
                return;
            }
            self.remote_ui = None;
            self.request_window_redraw(window_id);
            return;
        }

        let phase_kind = self.remote_ui.as_ref().and_then(|session| {
            (session.window_id == window_id).then_some(match session.phase {
                RemoteUiPhase::EndpointInput { .. } => 0,
                RemoteUiPhase::Picker { .. } => 1,
                RemoteUiPhase::Retry { .. } => 2,
                RemoteUiPhase::Loading { .. }
                | RemoteUiPhase::Linking(_)
                | RemoteUiPhase::Error { .. }
                | RemoteUiPhase::HostDevices(_) => 3,
                RemoteUiPhase::Devices(_) => 4,
                RemoteUiPhase::Approval(_) => 5,
            })
        });
        match phase_kind {
            Some(0) => self.handle_remote_endpoint_key(window_id, event),
            Some(1) => self.handle_remote_picker_key(event_loop, window_id, event),
            Some(2) => self.handle_remote_retry_key(window_id, event),
            Some(3) | None => {}
            Some(4) => self.handle_device_menu_key(window_id, event),
            Some(5) => self.handle_approval_key(window_id, event),
            Some(_) => unreachable!(),
        }
    }

    fn handle_remote_retry_key(&mut self, window_id: WindowId, event: &KeyEvent) {
        if !matches!(event.logical_key, Key::Named(NamedKey::Enter)) {
            return;
        }
        let pane_id = self
            .remote_ui
            .as_ref()
            .and_then(|session| match &session.phase {
                RemoteUiPhase::Retry {
                    pane_id,
                    disabled_reason: None,
                } => Some(*pane_id),
                _ => None,
            });
        if let Some(pane_id) = pane_id {
            self.retry_remote_pane(window_id, pane_id);
        }
    }

    fn retry_remote_pane(&mut self, window_id: WindowId, pane_id: PaneId) {
        let retry_target = self
            .windows
            .get(&window_id)
            .and_then(|window| window.surfaces.get(&pane_id))
            .and_then(|surface| match &surface.transport {
                SurfaceTransport::Remote(remote) => Some((
                    remote.state.lock().clone(),
                    remote.identity.endpoint.clone(),
                    remote.server_instance(),
                    Arc::clone(&surface.terminal),
                )),
                SurfaceTransport::Local(_) => None,
            });
        let Some((state, endpoint, server_instance, terminal)) = retry_target else {
            self.remote_ui = Some(RemoteUiSession::error(
                window_id,
                "Remote pane is no longer available.",
            ));
            self.request_window_redraw(window_id);
            return;
        };

        match remote_retry_gate(
            &state,
            &endpoint,
            server_instance.as_deref(),
            self.config.client_token.as_deref(),
        ) {
            RemoteRetryGate::Disabled(reason) => {
                self.remote_ui = Some(RemoteUiSession {
                    window_id,
                    phase: RemoteUiPhase::Retry {
                        pane_id,
                        disabled_reason: Some(reason.to_string()),
                    },
                    opened_at: Instant::now(),
                });
                self.request_window_redraw(window_id);
            }
            RemoteRetryGate::MissingToken => {
                self.remote_ui = Some(RemoteUiSession::error(window_id, MISSING_TOKEN_MESSAGE));
                self.request_window_redraw(window_id);
            }
            RemoteRetryGate::ChooseAgain => {
                let message = if self.remote_viewer.is_configured() {
                    CHOOSE_AGAIN_MESSAGE
                } else {
                    MISSING_HUB_MESSAGE
                };
                write_remote_status(&terminal, message);
                self.remote_ui = Some(RemoteUiSession::error(window_id, message));
                self.request_window_redraw(window_id);
            }
            RemoteRetryGate::InvalidEndpoint(error) => {
                self.remote_ui = Some(RemoteUiSession::error(
                    window_id,
                    format!("Saved remote endpoint is invalid: {error}"),
                ));
                self.request_window_redraw(window_id);
            }
            RemoteRetryGate::Warn(endpoint) => {
                self.open_detached_remote_retry_warning(window_id, pane_id, endpoint);
            }
            RemoteRetryGate::Start(place) => {
                self.start_detached_remote_connection(window_id, pane_id, place);
            }
        }
    }

    fn handle_remote_endpoint_key(&mut self, window_id: WindowId, event: &KeyEvent) {
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => {
                let endpoint = self
                    .remote_ui
                    .as_ref()
                    .and_then(|session| match &session.phase {
                        RemoteUiPhase::EndpointInput { buffer, .. } => Some(buffer.clone()),
                        _ => None,
                    });
                let Some(endpoint) = endpoint else {
                    return;
                };
                match remote_start_gate(
                    Some(endpoint.as_str()),
                    self.config.client_token.as_deref(),
                ) {
                    RemoteStartGate::MissingToken => {
                        self.remote_ui =
                            Some(RemoteUiSession::error(window_id, MISSING_TOKEN_MESSAGE));
                    }
                    RemoteStartGate::EndpointInput { seed, error } => {
                        self.remote_ui =
                            Some(RemoteUiSession::endpoint_input(window_id, seed, error));
                    }
                    RemoteStartGate::Warn(endpoint) => {
                        self.open_remote_warning(window_id, endpoint);
                        return;
                    }
                    RemoteStartGate::Start(endpoint) => {
                        self.start_remote_discovery(window_id, RemoteSource::Address(endpoint));
                        return;
                    }
                }
                self.request_window_redraw(window_id);
            }
            Key::Named(NamedKey::Backspace) => {
                if let Some(RemoteUiPhase::EndpointInput {
                    buffer,
                    validation_error,
                }) = self.remote_ui.as_mut().map(|session| &mut session.phase)
                {
                    buffer.pop();
                    *validation_error = None;
                }
                self.request_window_redraw(window_id);
            }
            _ if !crate::app::input_ops::chord_is_not_text(self.modifiers) => {
                if let Some(text) = event.text.as_deref() {
                    self.push_remote_ui_text(text);
                    self.request_window_redraw(window_id);
                }
            }
            _ => {}
        }
    }

    fn handle_remote_picker_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: &KeyEvent,
    ) {
        match &event.logical_key {
            Key::Named(NamedKey::ArrowUp) => {
                if let Some(RemoteUiPhase::Picker { picker, .. }) =
                    self.remote_ui.as_mut().map(|session| &mut session.phase)
                {
                    picker.move_up();
                }
                self.request_window_redraw(window_id);
            }
            Key::Named(NamedKey::ArrowDown) => {
                if let Some(RemoteUiPhase::Picker { picker, .. }) =
                    self.remote_ui.as_mut().map(|session| &mut session.phase)
                {
                    picker.move_down();
                }
                self.request_window_redraw(window_id);
            }
            Key::Named(NamedKey::Enter) => {
                let selected = self
                    .remote_ui
                    .as_ref()
                    .and_then(|session| match &session.phase {
                        RemoteUiPhase::Picker {
                            source,
                            list,
                            picker,
                        } => picker
                            .selected_choice()
                            .map(|choice| (source.clone(), list.server_instance.clone(), choice)),
                        _ => None,
                    });
                let Some((source, listed_by, choice)) = selected else {
                    return;
                };
                match choice {
                    RemotePickerChoice::ExistingPane {
                        pane_id,
                        cached_title,
                    } => {
                        let _ = self.launch_remote_surface(
                            event_loop,
                            window_id,
                            source,
                            listed_by,
                            pane_id,
                            cached_title,
                        );
                    }
                    RemotePickerChoice::OpenWindows(choice) => {
                        self.remote_ui = None;
                        if let RemoteSource::Device(lease) = &source {
                            self.open_windows_of(event_loop, lease, listed_by, choice);
                        }
                        self.request_window_redraw(window_id);
                    }
                    choice @ (RemotePickerChoice::CreateNewTab
                    | RemotePickerChoice::CreateSplit { .. }) => {
                        self.start_remote_create(window_id, source, listed_by, choice)
                    }
                }
            }
            _ => {}
        }
    }

    /// Characters in the endpoint input field (0 outside that phase), for
    /// the IME candidate-window anchor.
    pub(in crate::app) fn remote_ui_input_chars(&self) -> usize {
        match self.remote_ui.as_ref().map(|session| &session.phase) {
            Some(RemoteUiPhase::EndpointInput { buffer, .. }) => buffer.chars().count(),
            _ => 0,
        }
    }

    pub(in crate::app) fn push_remote_ui_text(&mut self, text: &str) {
        let filtered = text
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        if filtered.is_empty() {
            return;
        }
        if let Some(RemoteUiPhase::EndpointInput {
            buffer,
            validation_error,
        }) = self.remote_ui.as_mut().map(|session| &mut session.phase)
        {
            buffer.push_str(&filtered);
            *validation_error = None;
        }
    }

    pub(in crate::app) fn remote_ui_snapshot(
        &self,
        window_id: WindowId,
    ) -> Option<(CommandPaletteSnapshot, Instant)> {
        let session = self
            .remote_ui
            .as_ref()
            .filter(|session| session.window_id == window_id)?;
        let snapshot = match &session.phase {
            RemoteUiPhase::EndpointInput {
                buffer,
                validation_error,
            } => {
                let mut query = buffer.clone();
                query.push_str(self.modal_preedit_for(window_id, ModalImeTarget::RemoteUi));
                let mut rows = vec![PaletteRow::Header {
                    label: "Remote endpoint (host:port)".to_string(),
                }];
                if let Some(error) = validation_error {
                    rows.push(PaletteRow::Entry {
                        title: format!("Invalid endpoint — {error}"),
                        hint: Some("Edit and press Enter".to_string()),
                        match_positions: Vec::new(),
                        enabled: false,
                    });
                }
                CommandPaletteSnapshot {
                    query,
                    rows,
                    selected: 0,
                    total_entries: 0,
                    query_caret: None,
                }
            }
            RemoteUiPhase::Devices(menu) => menu.snapshot(),
            RemoteUiPhase::Approval(approval) => {
                approval.snapshot_when(self.shows_whole_fingerprint(window_id, approval))
            }
            RemoteUiPhase::Linking(lease) => status_snapshot(&link_problem(lease), "Esc to close"),
            RemoteUiPhase::Loading { message, .. } => status_snapshot(message, "Please wait"),
            RemoteUiPhase::Error { message } => status_snapshot(message, "Esc to close"),
            RemoteUiPhase::HostDevices(devices) => self.remote_devices_snapshot(window_id, devices),
            RemoteUiPhase::Retry {
                disabled_reason, ..
            } => {
                let enabled = disabled_reason.is_none();
                CommandPaletteSnapshot {
                    query: "Remote connection".to_string(),
                    rows: vec![PaletteRow::Entry {
                        title: match disabled_reason {
                            Some(reason) => format!("Retry Attach — Disabled: {reason}"),
                            None => "Retry Attach".to_string(),
                        },
                        hint: Some("Enter".to_string()),
                        match_positions: Vec::new(),
                        enabled,
                    }],
                    selected: 0,
                    total_entries: 1,
                    query_caret: None,
                }
            }
            RemoteUiPhase::Picker { list, picker, .. } => CommandPaletteSnapshot {
                query: list.heading(picker.panel_count).to_string(),
                rows: picker
                    .items
                    .iter()
                    .map(|item| PaletteRow::Entry {
                        title: item.display_label(),
                        hint: item.hint.clone(),
                        match_positions: Vec::new(),
                        enabled: item.enabled(),
                    })
                    .collect(),
                selected: picker.selected,
                total_entries: picker.items.len(),
                query_caret: None,
            },
        };
        Some((snapshot, session.opened_at))
    }

    fn start_detached_remote_connection(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        place: RemotePlace,
    ) {
        let place_text = place.to_string();
        let remote_parts = self
            .windows
            .get(&window_id)
            .and_then(|window| window.surfaces.get(&pane_id))
            .and_then(|surface| match &surface.transport {
                SurfaceTransport::Remote(remote)
                    if remote.identity.endpoint == place_text
                        && matches!(
                            *remote.state.lock(),
                            crate::remote_attach::RemoteAttachState::Detached
                        ) =>
                {
                    Some((
                        Arc::clone(&surface.terminal),
                        Arc::clone(&surface.overview_snapshot),
                        Arc::clone(&remote.state),
                        Arc::clone(&remote.attempts_past_largest),
                        remote.identity.pane_id,
                        remote.server_instance(),
                        remote.connection.is_some(),
                    ))
                }
                SurfaceTransport::Remote(_) | SurfaceTransport::Local(_) => None,
            });
        let Some((
            terminal,
            overview_snapshot,
            remote_state,
            attempts_past_largest,
            remote_pane_id,
            server_instance,
            has_connection,
        )) = remote_parts
        else {
            self.remote_ui = Some(RemoteUiSession::error(
                window_id,
                "Remote pane is no longer detached.",
            ));
            self.request_window_redraw(window_id);
            return;
        };

        let links = match &place {
            RemotePlace::Address(_) => DeviceLinks::new(),
            RemotePlace::Device(name) => match self.lease_device(name) {
                Some(lease) => links_of(&lease),
                None => {
                    self.remote_ui = Some(RemoteUiSession::error(window_id, MISSING_HUB_MESSAGE));
                    self.request_window_redraw(window_id);
                    return;
                }
            },
        };
        let target = match remote_target(
            place,
            remote_pane_id,
            self.config.client_token.as_deref(),
            &links,
        ) {
            Ok(target) => target,
            Err(message) => {
                self.remote_ui = Some(RemoteUiSession::error(window_id, message));
                self.request_window_redraw(window_id);
                return;
            }
        };
        if has_connection {
            let retried = self
                .windows
                .get(&window_id)
                .and_then(|window| window.surfaces.get(&pane_id))
                .and_then(|surface| match &surface.transport {
                    SurfaceTransport::Remote(remote) => remote.connection.as_ref(),
                    SurfaceTransport::Local(_) => None,
                })
                .is_some_and(|connection| connection.manual_retry(target));
            if retried {
                self.remote_ui = None;
            } else {
                self.remote_ui = Some(RemoteUiSession::error(
                    window_id,
                    "Unable to retry the remote connection.",
                ));
            }
            self.request_window_redraw(window_id);
            return;
        }
        write_remote_status(&terminal, "Connecting to remote pane…");
        let connection = match crate::remote_attach::spawn_remote_connection(
            ListedPane {
                target,
                server_instance,
                mirrored: None,
            },
            Arc::clone(&terminal),
            remote_state,
            attempts_past_largest,
            crate::io_thread::OverviewPublish {
                slot: overview_snapshot,
                visible: Arc::clone(&self.overview_visible_gate),
            },
            self.proxy.clone(),
            window_id,
            pane_id,
        ) {
            Ok(connection) => connection,
            Err(error) => {
                write_remote_status(&terminal, "Failed to start remote connection.");
                log::warn!("failed to restart remote connection manager: {error}");
                self.remote_ui = Some(RemoteUiSession::error(
                    window_id,
                    "Unable to retry the remote connection.",
                ));
                self.request_window_redraw(window_id);
                return;
            }
        };
        if let Some(SurfaceTransport::Remote(remote)) = self
            .windows
            .get_mut(&window_id)
            .and_then(|window| window.surfaces.get_mut(&pane_id))
            .map(|surface| &mut surface.transport)
        {
            remote.connection = Some(connection);
        }
        self.remote_ui = None;
        self.request_window_redraw(window_id);
    }

    fn launch_remote_surface(
        &mut self,
        event_loop: &ActiveEventLoop,
        source_window_id: WindowId,
        source: RemoteSource,
        listed_by: String,
        remote_pane_id: u64,
        cached_title: Option<String>,
    ) -> RemoteSurfaceLaunchOutcome {
        let Some(source_group) = self
            .windows
            .get(&source_window_id)
            .map(|window| window.group)
        else {
            return RemoteSurfaceLaunchOutcome::FailedBeforeSurface;
        };
        let target = match remote_target(
            source.place(),
            remote_pane_id,
            self.config.client_token.as_deref(),
            &source.links(),
        ) {
            Ok(target) => target,
            Err(message) => {
                self.remote_ui = Some(RemoteUiSession::error(source_window_id, message));
                self.request_window_redraw(source_window_id);
                return RemoteSurfaceLaunchOutcome::FailedBeforeSurface;
            }
        };
        let identity = crate::remote_attach::RemotePaneIdentity {
            endpoint: source.place().to_string(),
            pane_id: remote_pane_id,
            cached_title,
            server_instance: Some(listed_by.clone()),
        };
        let window_id = match self.spawn_detached_remote_tab_in_group(
            event_loop,
            source_group,
            identity.clone(),
        ) {
            Ok(window_id) => window_id,
            Err(error) => {
                self.remote_ui = Some(RemoteUiSession::error(
                    source_window_id,
                    format!("Unable to open remote tab: {error:#}"),
                ));
                self.request_window_redraw(source_window_id);
                return RemoteSurfaceLaunchOutcome::FailedBeforeSurface;
            }
        };
        let Some(pane_id) = self.windows.get(&window_id).map(|state| state.focused_pane) else {
            return RemoteSurfaceLaunchOutcome::FailedBeforeSurface;
        };
        let remote_parts = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .and_then(|surface| match &surface.transport {
                SurfaceTransport::Remote(remote) => Some((
                    Arc::clone(&surface.terminal),
                    Arc::clone(&surface.overview_snapshot),
                    Arc::clone(&remote.state),
                    Arc::clone(&remote.attempts_past_largest),
                )),
                SurfaceTransport::Local(_) => None,
            });
        let Some((terminal, overview_snapshot, remote_state, attempts_past_largest)) = remote_parts
        else {
            return RemoteSurfaceLaunchOutcome::FailedBeforeSurface;
        };
        write_remote_status(&terminal, "Connecting to remote pane…");
        let connection = match crate::remote_attach::spawn_remote_connection(
            ListedPane {
                target,
                server_instance: Some(listed_by),
                mirrored: None,
            },
            Arc::clone(&terminal),
            remote_state,
            attempts_past_largest,
            crate::io_thread::OverviewPublish {
                slot: overview_snapshot,
                visible: Arc::clone(&self.overview_visible_gate),
            },
            self.proxy.clone(),
            window_id,
            pane_id,
        ) {
            Ok(connection) => connection,
            Err(error) => {
                write_remote_status(&terminal, "Failed to start remote connection.");
                log::warn!("failed to start remote connection manager: {error}");
                self.remote_ui = None;
                self.request_window_redraw(window_id);
                return RemoteSurfaceLaunchOutcome::LocalSurfaceReady;
            }
        };
        if let Some(SurfaceTransport::Remote(remote)) = self
            .windows
            .get_mut(&window_id)
            .and_then(|state| state.surfaces.get_mut(&pane_id))
            .map(|surface| &mut surface.transport)
        {
            remote.connection = Some(connection);
        }
        self.remote_ui = None;
        self.request_window_redraw(window_id);
        RemoteSurfaceLaunchOutcome::LocalSurfaceReady
    }
}

fn status_snapshot(message: &str, hint: &str) -> CommandPaletteSnapshot {
    CommandPaletteSnapshot {
        query: "Attach Remote".to_string(),
        rows: vec![PaletteRow::Entry {
            title: message.to_string(),
            hint: Some(hint.to_string()),
            match_positions: Vec::new(),
            enabled: false,
        }],
        selected: 0,
        total_entries: 0,
        query_caret: None,
    }
}

fn remote_warning_message(endpoint: &crate::remote_attach::RemoteEndpoint) -> String {
    format!(
        "This connection is not encrypted by Noa. Connect to {} only over a trusted LAN or protected tunnel?",
        endpoint.authority()
    )
}

fn old_row_closes(
    is_last_pane: bool,
    floats: &crate::floating::FloatSet,
    workers_elsewhere: &[(WindowId, PaneId)],
) -> bool {
    !is_last_pane && floats.is_empty() && workers_elsewhere.is_empty()
}

pub(super) fn write_remote_status(terminal: &Arc<Mutex<Terminal>>, message: &str) {
    let mut terminal = terminal.lock();
    let mut stream = noa_vt::Stream::new();
    let bytes = format!("\x1b[2J\x1b[H{message}\r\n");
    stream.feed(bytes.as_bytes(), &mut *terminal);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(pane_id: u64, name: &str) -> noa_ipc::Panel {
        noa_ipc::Panel {
            auto_approve: None,
            window_group_id: noa_ipc::WireId(1),
            window_id: noa_ipc::WireId(1),
            pane_id: noa_ipc::WireId(pane_id),
            name: name.to_string(),
            cwd: format!("/work/{name}"),
            branch: None,
            process: None,
            busy: false,
            attention: false,
            attachable: true,
            preview: Vec::new(),
            surface_id: None,
            agent: None,
            exit: None,
            parent_pane_id: None,
            label: None,
            spawn: None,
        }
    }

    #[test]
    fn a_row_of_a_list_from_before_a_restart_creates_nothing_and_reads_the_list_again() {
        use crate::remote_attach::device_tests::EchoShell;
        let token = "token";
        let server = noa_ipc::Server::start(
            noa_ipc::ServerConfig {
                port: 0,
                bind_addr: noa_ipc::ServerConfig::DEFAULT_BIND_ADDR,
                token: token.to_owned(),
                allowed_scopes: requested_discovery_scopes(),
                hello_deadline: noa_ipc::ServerConfig::DEFAULT_HELLO_DEADLINE,
                handshake_timeout: noa_ipc::ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
                max_connections: noa_ipc::ServerConfig::DEFAULT_MAX_CONNECTIONS,
            },
            Arc::new(EchoShell::default()),
            noa_ipc::Broadcaster::new(),
        )
        .unwrap();
        let access = RemoteAccess::Address {
            endpoint: RemoteEndpoint::parse(&format!("127.0.0.1:{}", server.port())).unwrap(),
            token: token.to_owned(),
        };
        let mut client = access.connect().unwrap();
        let read = |result: Result<RemoteWorkerPayload, String>| match result {
            Ok(RemoteWorkerPayload::Discovery(discovery)) => discovery.origin,
            Ok(RemoteWorkerPayload::PaneReady { .. }) => panic!("a pane was created"),
            Err(error) => panic!("{error}"),
        };
        let first = read(discover(&mut client, &access, ReadBecause::Asked));
        assert_eq!(first.server_instance, client.server_instance_id());
        assert_eq!(first.heading(1), "Select a remote pane");

        for choice in [
            RemotePickerChoice::CreateSplit { pane_id: 7 },
            RemotePickerChoice::CreateNewTab,
        ] {
            let again = read(create_pane(&access, "before the restart", choice.clone()));
            assert_eq!(again.server_instance, first.server_instance);
            assert_eq!(
                again.heading(1),
                "Noa restarted there, nothing attached. Select again"
            );
            let asked = create_pane(&access, &again.server_instance, choice);
            assert!(asked.is_err_and(|error| error.starts_with("Remote pane creation failed")));
        }
    }

    #[test]
    fn a_float_opened_while_an_old_row_waits_keeps_its_tab() {
        use crate::floating::{FloatLayout, FloatMetrics, FloatSet};
        let (waiting, float) = (PaneId::new(1), PaneId::new(2));
        let area = PaneRectApp::new(0, 0, 1000, 600);
        let panes = [(waiting, area)];
        let layout = FloatLayout {
            tab: area,
            window: area,
            panes: &panes,
            zoomed: None,
            pane_anchors_hidden: false,
        };
        let metrics = FloatMetrics {
            cell_w: 10,
            cell_h: 20,
            pad_w: 0,
            pad_h: 0,
            pad_left: 0,
        };
        let mut floats = FloatSet::default();
        assert!(old_row_closes(false, &floats, &[]));
        assert!(!old_row_closes(true, &floats, &[]));
        let worker = (WindowId::from(1u64), float);
        assert!(!old_row_closes(false, &floats, &[worker]));

        floats.create(float, waiting, &layout, metrics).unwrap();
        for _anchor in ["pane", "tab", "window"] {
            assert!(!old_row_closes(false, &floats, &[]));
            floats.cycle_anchor(float, &layout, metrics).unwrap();
        }
    }

    #[test]
    fn a_problem_with_a_device_repeats_nothing_that_the_device_sent() {
        use noa_ipc::ClientError;
        let sent = || "\x1b[31mtoken-of-the-peer".to_string();
        for error in [
            ClientError::InvalidInput(sent()),
            ClientError::Transport(sent()),
            ClientError::HandshakeDropped(sent()),
            ClientError::Timeout(sent()),
            ClientError::Protocol(sent()),
            ClientError::Rpc {
                code: -32000,
                message: sent(),
            },
            ClientError::AttachHandshakeFailure,
            ClientError::TooManyConnections(sent()),
            ClientError::MessageTooBig(sent()),
            ClientError::Closed(sent()),
            ClientError::AttachHeld {
                holder: Some(sent()),
                can_take_over: true,
            },
        ] {
            assert!(!client_problem(&error).contains("peer"), "{error}");
        }
    }

    #[test]
    fn a_held_pane_names_the_device_that_has_it() {
        let held = |holder: Option<&str>| {
            client_problem(&noa_ipc::ClientError::AttachHeld {
                holder: holder.map(str::to_owned),
                can_take_over: false,
            })
        };
        assert_eq!(held(Some("office-mbp")), "office-mbp has the pane");
        assert_eq!(held(None), "another device has the pane");
        assert_eq!(held(Some("Office MBP")), "another device has the pane");
    }

    #[test]
    fn the_device_list_names_the_focused_pane_unless_it_is_connected() {
        use crate::remote_attach::RemoteAttachState;
        let id = PaneId::new(7);
        let row = |state: &RemoteAttachState, problem: Option<&str>| {
            unconnected_pane(id, state, || problem.map(str::to_string))
        };
        assert_eq!(row(&RemoteAttachState::Connected, None), None);
        let unconnected = |reconnecting: Option<&str>| {
            Some(UnconnectedPane {
                id,
                reconnecting: reconnecting.map(str::to_string),
            })
        };
        assert_eq!(row(&RemoteAttachState::Detached, None), unconnected(None));
        let reconnecting = RemoteAttachState::Reconnecting {
            attempt: 1,
            delay: Duration::from_secs(1),
        };
        assert_eq!(
            row(&reconnecting, Some("offline")),
            unconnected(Some("offline"))
        );
        assert_eq!(row(&reconnecting, None), unconnected(Some("connecting")));
    }

    #[test]
    fn missing_token_stops_before_endpoint_prompt_or_worker_gate() {
        assert!(matches!(
            remote_start_gate(Some("127.0.0.1:61771"), None),
            RemoteStartGate::MissingToken
        ));
        assert_eq!(
            MISSING_TOKEN_MESSAGE,
            "Set client-token or client-token-file in config."
        );
    }

    #[test]
    fn created_pane_cleanup_is_required_until_local_surface_is_ready() {
        assert!(RemoteSurfaceLaunchOutcome::FailedBeforeSurface.requires_created_pane_cleanup());
        assert!(!RemoteSurfaceLaunchOutcome::LocalSurfaceReady.requires_created_pane_cleanup());
    }

    #[test]
    fn failed_event_publish_returns_result_and_clears_pending_ownership() {
        let pending = Mutex::new(HashMap::new());
        let unpublished = publish_pending_result(&pending, 41, "pane-ready", || false);
        assert_eq!(unpublished, Some("pane-ready"));
        assert!(pending.lock().is_empty());

        let unpublished = publish_pending_result(&pending, 42, "discovery", || true);
        assert_eq!(unpublished, None);
        assert_eq!(pending.lock().remove(&42), Some("discovery"));
    }

    #[test]
    fn shutdown_joins_workers_before_draining_pending_results() {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let worker_pending = Arc::clone(&pending);
        let mut workers = vec![std::thread::spawn(move || {
            worker_pending.lock().insert(9, "created-pane");
        })];
        let mut cleaned = Vec::new();

        join_workers_and_drain_pending(&mut workers, pending.as_ref(), |result| {
            cleaned.push(result);
        });

        assert!(workers.is_empty());
        assert!(pending.lock().is_empty());
        assert_eq!(cleaned, ["created-pane"]);
    }

    #[test]
    fn non_loopback_warning_precedes_worker_and_cancel_yields_no_request() {
        let endpoint = match remote_start_gate(Some("192.0.2.10:61771"), Some("token")) {
            RemoteStartGate::Warn(endpoint) => endpoint,
            _ => panic!("non-loopback endpoint must stop at the warning gate"),
        };
        assert!(warning_worker_endpoint(false, endpoint.clone()).is_none());
        assert_eq!(
            warning_worker_endpoint(true, endpoint).unwrap().authority(),
            "192.0.2.10:61771"
        );
    }

    #[test]
    fn picker_rows_are_stable_and_disabled_reasons_are_visible() {
        let picker = RemotePicker::new(
            vec![panel(9, "late"), panel(2, "early")],
            noa_ipc::ScopeSet::from_strings(["read", "attach"]),
        );
        assert!(picker.items[0].label.starts_with("early"));
        assert!(picker.items[1].label.starts_with("late"));
        assert_eq!(picker.items[2].label, "Create New Tab");
        assert!(
            picker.items[2]
                .display_label()
                .contains("Disabled: Control scope was not granted.")
        );
        assert!(
            picker.items[3]
                .display_label()
                .contains("Disabled: Control scope was not granted.")
        );
    }

    #[test]
    fn picker_skips_panels_without_a_raw_attach_endpoint() {
        let mut unavailable = panel(2, "remote-hop");
        unavailable.attachable = false;
        let picker = RemotePicker::new(
            vec![unavailable, panel(7, "local-shell")],
            noa_ipc::ScopeSet::from_strings(["read", "attach"]),
        );

        assert!(
            picker.items[0]
                .display_label()
                .contains("Disabled: This pane does not expose a raw attach endpoint.")
        );
        assert!(matches!(
            picker.selected_choice(),
            Some(RemotePickerChoice::ExistingPane { pane_id: 7, .. })
        ));
    }

    fn window(id: u64, tabs: &[(&str, &[u64])]) -> WindowLayout {
        use noa_ipc::layout::{FloatLayout, FloatState, LayoutNode};
        let tab = |(title, panes): &(&str, &[u64])| TabLayout {
            auto_approve: false,
            floats: panes[1..]
                .iter()
                .map(|pane| FloatLayout {
                    cols: 80,
                    h: 0.5,
                    pane_id: (*pane).into(),
                    rows: 24,
                    state: FloatState::Normal,
                    w: 0.5,
                    x: 0.0,
                    y: 0.0,
                })
                .collect(),
            operated_by: None,
            root: Some(LayoutNode::Pane {
                cols: 80,
                pane_id: panes[0].into(),
                rows: 24,
            }),
            title: (*title).to_owned(),
            unlisted_splits: false,
            window_id: panes[0].into(),
        };
        WindowLayout {
            revision: 1,
            tabs: tabs.iter().map(tab).collect(),
            window_group_id: id.into(),
        }
    }

    #[test]
    fn the_picker_of_a_device_offers_all_windows_then_each_then_single_panes() {
        let mut picker = RemotePicker::new(
            vec![panel(7, "shell")],
            noa_ipc::ScopeSet::from_strings(["read", "control", "attach"]),
        );
        let windows = [
            window(3, &[("build\x1b", &[7, 8]), ("logs", &[9])]),
            window(4, &[(" ", &[10])]),
        ];
        picker.offer_windows(&windows);
        let rows: Vec<(&str, Option<&str>)> = picker
            .items
            .iter()
            .map(|item| (item.label.as_str(), item.hint.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("Open All Windows", Some("2 windows")),
                ("Window: build and 1 more tab", Some("3 panes")),
                ("Window: Untitled", Some("1 pane")),
                ("shell — /work/shell", Some("Pane 7")),
                ("Create New Tab", None),
                ("Create Split", Some("From Pane 7")),
            ]
        );
        assert_eq!(
            picker.selected_choice(),
            Some(RemotePickerChoice::OpenWindows(WindowChoice::All))
        );
        picker.move_down();
        picker.move_down();
        assert_eq!(
            picker.selected_choice(),
            Some(RemotePickerChoice::OpenWindows(WindowChoice::One(4)))
        );
    }

    #[test]
    fn a_device_without_windows_leaves_the_single_panes_first() {
        let mut picker = RemotePicker::new(
            vec![panel(7, "shell")],
            noa_ipc::ScopeSet::from_strings(["read", "control", "attach"]),
        );
        picker.offer_windows(&[]);
        assert_eq!(
            picker.items[0].display_label(),
            "Open All Windows — Disabled: No window is open there."
        );
        assert!(matches!(
            picker.selected_choice(),
            Some(RemotePickerChoice::ExistingPane { pane_id: 7, .. })
        ));
    }

    #[test]
    fn picker_navigation_and_create_options_dispatch_existing_rpcs() {
        let mut picker = RemotePicker::new(
            vec![panel(7, "shell")],
            noa_ipc::ScopeSet::from_strings(["read", "control", "attach"]),
        );
        assert!(matches!(
            picker.selected_choice(),
            Some(RemotePickerChoice::ExistingPane { pane_id: 7, .. })
        ));
        picker.move_down();
        assert_eq!(
            picker.selected_choice(),
            Some(RemotePickerChoice::CreateNewTab)
        );
        picker.move_down();
        assert_eq!(
            picker.selected_choice(),
            Some(RemotePickerChoice::CreateSplit { pane_id: 7 })
        );
        assert_eq!(
            picker.items[picker.selected].hint.as_deref(),
            Some("From Pane 7")
        );
        picker.move_down();
        assert_eq!(
            picker.selected_choice(),
            Some(RemotePickerChoice::CreateSplit { pane_id: 7 })
        );
        picker.move_up();
        assert_eq!(
            picker.selected_choice(),
            Some(RemotePickerChoice::CreateNewTab)
        );
    }

    #[test]
    fn focused_retry_is_enabled_only_for_detached_remote_state() {
        assert_eq!(
            retry_disabled_reason(&crate::remote_attach::RemoteAttachState::Detached),
            None
        );
        assert_eq!(
            retry_disabled_reason(&crate::remote_attach::RemoteAttachState::Connected),
            Some("Remote pane is already connected.")
        );
        assert_eq!(
            retry_disabled_reason(&crate::remote_attach::RemoteAttachState::Reconnecting {
                attempt: 3,
                delay: Duration::from_secs(4),
            }),
            Some("Remote reconnect is already in progress.")
        );
    }

    #[test]
    fn restored_detached_retry_requires_warning_before_same_pane_connection() {
        let detached = crate::remote_attach::RemoteAttachState::Detached;
        assert!(matches!(
            remote_retry_gate(&detached, "192.0.2.10:61771", None, Some("token")),
            RemoteRetryGate::Warn(_)
        ));
        assert!(matches!(
            remote_retry_gate(&detached, "127.0.0.1:61771", None, Some("new-token")),
            RemoteRetryGate::Start(_)
        ));
        assert!(matches!(
            remote_retry_gate(&detached, "127.0.0.1:61771", None, None),
            RemoteRetryGate::MissingToken
        ));
        assert!(matches!(
            remote_retry_gate(&detached, "127.0.0.1:61771", None, Some("token")),
            RemoteRetryGate::Start(_)
        ));
        let warning_endpoint =
            match remote_retry_gate(&detached, "192.0.2.10:61771", None, Some("token")) {
                RemoteRetryGate::Warn(endpoint) => endpoint,
                _ => panic!("restored non-loopback retry must require confirmation"),
            };
        assert_eq!(
            remote_warning_message(&warning_endpoint),
            "This connection is not encrypted by Noa. Connect to 192.0.2.10:61771 only over a trusted LAN or protected tunnel?"
        );
        assert!(matches!(
            remote_retry_gate(&detached, "192.0.2.10:61771", None, None),
            RemoteRetryGate::MissingToken
        ));
    }

    #[derive(Default)]
    struct DownLink(crate::remote_attach::PanesHere);

    impl crate::remote_attach::DeviceLink for DownLink {
        fn access_if_up(&self) -> Option<crate::remote_attach::LinkAccess> {
            None
        }

        fn wake_on_change(&self, _wake: crate::remote_attach::LinkWake) {}

        fn panes_here(&self) -> &crate::remote_attach::PanesHere {
            &self.0
        }
    }

    #[test]
    fn a_detached_device_retry_needs_its_link_and_neither_a_warning_nor_a_config_token() {
        let detached = crate::remote_attach::RemoteAttachState::Detached;
        let RemoteRetryGate::Start(place) =
            remote_retry_gate(&detached, "device:home-mini", Some("a"), None)
        else {
            panic!("a device retry must start at once");
        };
        assert_eq!(place.to_string(), "device:home-mini");
        assert!(matches!(
            remote_retry_gate(
                &crate::remote_attach::RemoteAttachState::Reconnecting {
                    attempt: 11,
                    delay: Duration::from_secs(30),
                },
                "device:home-mini",
                Some("a"),
                None
            ),
            RemoteRetryGate::Disabled(_)
        ));

        let mut links = DeviceLinks::new();
        assert_eq!(
            remote_target(place.clone(), 19, Some("config-token"), &links).err(),
            Some("There is no link to device home-mini.".to_string())
        );
        links.insert("home-mini".parse().unwrap(), Arc::new(DownLink::default()));
        assert!(matches!(
            remote_target(place, 19, None, &links),
            Ok(RemoteTarget::Device { device, pane_id: 19, .. })
                if device.to_string() == "home-mini"
        ));
    }

    fn restored(remote: &str) -> RemoteSurfaceTransport {
        let session = session::parse(&format!(
            r#"{{"version":4,"focused_window":0,"windows":[{{"frame":null,"focused_tab":0,
            "tabs":[{{"focused_leaf":0,"title":null,"split":{{"type":"leaf","cwd":null,
            "remote":{remote}}}}}]}}]}}"#
        ))
        .unwrap();
        let saved = session.windows[0].tabs[0].split.first_leaf_remote();
        RemoteSurfaceTransport::detached(session_restore::saved_identity(saved.unwrap()))
    }

    fn retry_gate_of(pane: &RemoteSurfaceTransport) -> RemoteRetryGate {
        let instance = pane.server_instance();
        let state = pane.state.lock();
        remote_retry_gate(
            &state,
            &pane.identity.endpoint,
            instance.as_deref(),
            Some("t"),
        )
    }

    #[test]
    fn a_restored_device_pane_is_attached_only_to_the_server_it_was_listed_by() {
        use crate::remote_attach::RemoteAttachState::{Connected, Detached};
        use crate::remote_attach::device_tests::{Attempt, attempt_on};
        let pane = restored(
            r#"{"endpoint":"device:home-mini","device":true,"pane_id":19,"cached_title":null,
            "server_instance":"/a"}"#,
        );
        assert!(matches!(retry_gate_of(&pane), RemoteRetryGate::Start(_)));
        let attempt = |server: &str| {
            attempt_on(server, |target| ListedPane {
                target,
                server_instance: pane.server_instance(),
                mirrored: None,
            })
        };
        assert_eq!(
            attempt("/a"),
            Attempt {
                state: Connected,
                was_told_of_a_restart: false,
                attached: 1,
            }
        );
        assert_eq!(
            attempt("/b"),
            Attempt {
                state: Detached,
                was_told_of_a_restart: true,
                attached: 0,
            }
        );
    }

    #[test]
    fn a_restored_device_pane_of_an_unknown_server_is_chosen_again_and_an_address_is_retried() {
        for instance in ["", r#","server_instance":null"#, r#","server_instance":"""#] {
            let remote = |endpoint: &str| {
                restored(&format!(
                    r#"{{"endpoint":"{endpoint}","pane_id":19,"cached_title":null{instance}}}"#
                ))
            };
            let device = retry_gate_of(&remote("device:home-mini"));
            assert!(matches!(device, RemoteRetryGate::ChooseAgain), "{instance}");
            let address = retry_gate_of(&remote("127.0.0.1:61771"));
            assert!(matches!(address, RemoteRetryGate::Start(_)), "{instance}");
        }
    }

    #[test]
    fn an_address_an_older_noa_saved_for_a_host_called_device_is_retried_as_that_address() {
        let session = session::parse(
            r#"{"version":4,"focused_window":0,"windows":[{"frame":null,"focused_tab":0,
            "tabs":[{"focused_leaf":0,"title":null,"split":{"type":"leaf","cwd":null,
            "remote":{"endpoint":"device:61771","pane_id":19,"cached_title":null}}}]}]}"#,
        )
        .unwrap();
        let saved = session.windows[0].tabs[0]
            .split
            .first_leaf_remote()
            .unwrap();
        let detached = crate::remote_attach::RemoteAttachState::Detached;

        let RemoteRetryGate::Warn(endpoint) =
            remote_retry_gate(&detached, &saved.endpoint, None, Some("token"))
        else {
            panic!("an address outside this machine must be confirmed first");
        };
        assert!(
            endpoint
                .control_url()
                .eq_ignore_ascii_case("ws://device:61771/")
        );

        let place = RemotePlace::Address(endpoint);
        assert_eq!(place.to_string(), saved.endpoint);
        assert!(matches!(
            remote_target(place, 19, Some("token"), &DeviceLinks::new()),
            Ok(RemoteTarget::Address(_))
        ));
    }

    #[test]
    fn empty_picker_exposes_creation_and_never_turns_enter_into_retry() {
        let picker = RemotePicker::new(
            Vec::new(),
            noa_ipc::ScopeSet::from_strings(["control", "attach"]),
        );
        assert_eq!(picker.panel_count, 0);
        assert_eq!(
            picker.selected_choice(),
            Some(RemotePickerChoice::CreateNewTab)
        );
        assert!(
            picker.items[1]
                .display_label()
                .contains("No remote pane is available to split.")
        );
    }
}
