use std::{
    collections::{HashMap, VecDeque},
    ffi::CString,
    fs::{self, File},
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawFd, FromRawFd},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::Duration,
};

use block2::RcBlock;
use objc2::{
    AnyThread, ClassType, define_class,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSettings, UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use phase0_core::NotificationRoute;

use super::{ActivationSink, TEST_BODY, TEST_TITLE, deliver_activation};
use serde::Serialize;
use uuid::Uuid;

const NATIVE_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5);
// The authorization callback waits for a person to respond to a modal system
// prompt. Keep ordinary framework callbacks tight, but do not discard the
// first notification merely because the person took more than five seconds.
const AUTHORIZATION_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PENDING_ROUTES: usize = 512;
const ROUTE_SCHEMA: &str = "ade-notification-route-v1";
/// The identifier prefix that marks the notification the user asked for.
const TEST_IDENTIFIER_PREFIX: &str = "test-";
/// `userInfo` key carrying the frontend's foreground-presentation answer.
const FOREGROUND_KEY: &str = "adeForeground";
/// The only value that suppresses. Anything else — including a payload that
/// never set the key — presents, because invisibility is this feature's bug.
const FOREGROUND_SUPPRESS: &str = "suppress";

static ACTIVATION: OnceLock<Arc<dyn ActivationSink>> = OnceLock::new();
static ROUTES: OnceLock<Mutex<PendingRoutes>> = OnceLock::new();
static ROUTE_DIRECTORY: OnceLock<File> = OnceLock::new();
static NEXT_RECEIPT: AtomicU32 = AtomicU32::new(1);

#[derive(Default)]
struct PendingRoutes {
    entries: HashMap<String, NotificationRoute>,
    order: VecDeque<String>,
}

impl PendingRoutes {
    fn insert(&mut self, id: String, route: NotificationRoute) {
        while self.entries.len() >= MAX_PENDING_ROUTES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(id.clone());
        self.entries.insert(id, route);
    }

    fn take(&mut self, id: &str) -> Option<NotificationRoute> {
        let route = self.entries.remove(id);
        if route.is_some() {
            self.order.retain(|entry| entry != id);
        }
        route
    }
}

/// What the delegate shows for one notification while the app is frontmost.
///
/// Foreground suppression used to be total — `will_present` completed with no
/// options at all — so while the app was frontmost the system showed nothing,
/// for every notification, including the ones the frontend had already decided
/// were not on any pane the user can see. Focus is the frontend's fact, not
/// this process's, so its answer travels *on* the notification: this reads the
/// same `userInfo` the activation path already reads, which means there is no
/// side table to keep, bound, evict, or clean up on the error path.
///
/// The sound half is read off the content rather than decided again here, so
/// the banner and the sound cannot disagree with what was actually posted:
/// agent notifications carry no sound because the app plays its own cue for
/// the same transition, and the test notification carries one.
fn foreground_presentation(
    sound: bool,
    user_info: &NSDictionary,
) -> UNNotificationPresentationOptions {
    if notification_string(user_info, FOREGROUND_KEY).as_deref() == Some(FOREGROUND_SUPPRESS) {
        return UNNotificationPresentationOptions::empty();
    }
    let banner = UNNotificationPresentationOptions::Banner;
    if sound {
        banner | UNNotificationPresentationOptions::Sound
    } else {
        banner
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            notification: &UNNotification,
            completion: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // Only the pane the user is actually looking at represents its own
            // attention in-app. Everything else is as invisible as it would be
            // with the app in the background, so it is presented.
            let content = notification.request().content();
            let options = foreground_presentation(content.sound().is_some(), &content.userInfo());
            completion.call((options,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion: &block2::DynBlock<dyn Fn()>,
        ) {
            let notification = response.notification();
            let request = notification.request();
            let id = request.identifier().to_string();
            let route = if notification_route_token(request.content().userInfo(), &id) {
                let route = routes()
                    .lock()
                    .unwrap()
                    .take(&id)
                    .or_else(|| load_persisted_route(&id));
                remove_persisted_route(&id);
                route
            } else {
                None
            };
            if let (Some(activation), Some(route)) = (ACTIVATION.get(), route) {
                deliver_activation(activation.as_ref(), route);
            }
            completion.call(());
        }
    }
);

fn routes() -> &'static Mutex<PendingRoutes> {
    ROUTES.get_or_init(|| Mutex::new(PendingRoutes::default()))
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationReceipt {
    pub id: u32,
    pub actionable: bool,
}

#[derive(Clone)]
pub struct NativeNotifications {
    route_directory: Option<Arc<File>>,
    /// Whether UserNotifications may be touched at all in this process.
    bundled: bool,
    /// The request identifier of the notification each tag has on screen.
    tags: Arc<Mutex<HashMap<String, String>>>,
}

/// UserNotifications throws NSInternalInconsistencyException for any
/// process outside a real .app bundle — `tauri dev` runs the bare target
/// binary — so bundle-less runs must never touch the notification center.
///
/// Reading the executable path is deliberate: it needs no new objc2 features
/// and cannot itself throw.
fn running_from_bundle() -> bool {
    std::env::current_exe().is_ok_and(|path| {
        path.components().any(|component| {
            component
                .as_os_str()
                .to_str()
                .is_some_and(|s| s.ends_with(".app"))
        })
    })
}

/// One notification's parameters, named. Two of these are adjacent booleans,
/// which is the shape that silently swaps when passed positionally.
struct Posting<'a> {
    title: &'a str,
    body: &'a str,
    identifier: String,
    /// `Some` makes the notification actionable and requires route storage.
    route: Option<NotificationRoute>,
    present_in_foreground: bool,
    sound: bool,
}

impl NativeNotifications {
    pub fn new(activation: Arc<dyn ActivationSink>, data_dir: Option<PathBuf>) -> Self {
        let route_directory = data_dir
            .and_then(|directory| open_route_directory(&directory).ok())
            .map(Arc::new);
        if let Some(directory) = &route_directory
            && let Ok(clone) = directory.try_clone()
        {
            let _ = ROUTE_DIRECTORY.set(clone);
        }
        let _ = ACTIVATION.set(activation);
        let bundled = running_from_bundle();
        if bundled {
            let center = UNUserNotificationCenter::currentNotificationCenter();
            let delegate: Retained<NotificationDelegate> =
                unsafe { objc2::msg_send![NotificationDelegate::class(), new] };
            center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            // UNUserNotificationCenter.delegate is weak. This delegate is
            // exactly app-lifetime state and is released by process teardown.
            let _ = Retained::into_raw(delegate);
        }
        Self {
            route_directory,
            bundled,
            tags: Arc::default(),
        }
    }

    /// Shows a notification under `tag`, replacing the one already shown
    /// under it.
    pub fn notify(
        &self,
        tag: &str,
        title: &str,
        body: &str,
        route: NotificationRoute,
        request_action: bool,
        present_in_foreground: bool,
    ) -> Result<NotificationReceipt, String> {
        let identifier = Uuid::new_v4().to_string();
        let receipt = self.post(Posting {
            title,
            body,
            identifier: identifier.clone(),
            route: request_action.then_some(route),
            present_in_foreground,
            sound: false,
        })?;
        let replaced = self.tags.lock().unwrap().insert(tag.to_owned(), identifier);
        if let Some(replaced) = replaced {
            self.remove_delivered(&replaced);
        }
        Ok(receipt)
    }

    /// Takes the notification shown under `tag` off Notification Center.
    pub fn withdraw(&self, tag: &str) {
        let identifier = self.tags.lock().unwrap().remove(tag);
        if let Some(identifier) = identifier {
            self.remove_delivered(&identifier);
        }
    }

    fn remove_delivered(&self, identifier: &str) {
        if self.bundled {
            let identifiers = NSArray::from_retained_slice(&[NSString::from_str(identifier)]);
            let center = UNUserNotificationCenter::currentNotificationCenter();
            // An accepted request may not be delivered yet.
            center.removePendingNotificationRequestsWithIdentifiers(&identifiers);
            center.removeDeliveredNotificationsWithIdentifiers(&identifiers);
        }
        routes().lock().unwrap().take(identifier);
        remove_persisted_route(identifier);
    }

    /// The one notification a person can ask for directly.
    ///
    /// It carries no route — an actionable notification needs route storage
    /// that may not exist, and "did a banner appear" is the whole question.
    pub fn send_test_notification(&self) -> Result<NotificationReceipt, String> {
        self.post(Posting {
            title: TEST_TITLE,
            body: TEST_BODY,
            identifier: format!("{TEST_IDENTIFIER_PREFIX}{}", Uuid::new_v4()),
            route: None,
            present_in_foreground: true,
            sound: true,
        })
    }

    /// Raises the macOS permission prompt while the choice is still open, so it
    /// appears at launch rather than at the first agent event. Once the user
    /// has answered, macOS returns at once and nothing is shown. Blocks until
    /// the prompt is answered or times out, so callers run it off the main
    /// thread; the outcome is read later through `authorization_status`.
    pub fn request_authorization(&self) {
        if self.bundled {
            let _ = ensure_authorized(&UNUserNotificationCenter::currentNotificationCenter());
        }
    }

    /// What macOS says about this app, in the five words the UI knows.
    pub fn authorization_status(&self) -> Result<String, String> {
        if !self.bundled {
            // The same word the other backends use for "there is nothing here
            // to grant", so the UI keeps its one sentence per status rather
            // than meeting a sixth word it cannot render.
            return Ok("unsupported".to_owned());
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        Ok(authorization_status_name(notification_status(&center)?).to_owned())
    }

    fn post(&self, posting: Posting<'_>) -> Result<NotificationReceipt, String> {
        if !self.bundled {
            return Err("notifications are unavailable outside a bundled app".to_owned());
        }
        let Posting {
            title,
            body,
            identifier,
            route,
            present_in_foreground,
            sound,
        } = posting;
        let center = UNUserNotificationCenter::currentNotificationCenter();
        ensure_authorized(&center)?;

        let request_action = route.is_some();
        if let Some(route) = route {
            let directory = self
                .route_directory
                .as_ref()
                .ok_or_else(|| "actionable notification route storage is unavailable".to_owned())?;
            persist_route(directory, &identifier, &route)?;
            routes().lock().unwrap().insert(identifier.clone(), route);
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        if sound {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        let mut entries: Vec<(&str, &str)> = Vec::new();
        if request_action {
            entries.push(("adeRouteSchema", ROUTE_SCHEMA));
            entries.push(("adeRouteToken", &identifier));
        }
        if !present_in_foreground {
            entries.push((FOREGROUND_KEY, FOREGROUND_SUPPRESS));
        }
        if !entries.is_empty() {
            // SAFETY: this dictionary contains only NSString keys and values,
            // which are property-list types accepted by UserNotifications.
            unsafe { content.setUserInfo(&string_dictionary(&entries)) };
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&identifier),
            &content,
            None,
        );
        let (sender, receiver) = mpsc::sync_channel(1);
        let callback = RcBlock::new(move |error: *mut NSError| {
            let result = if error.is_null() {
                Ok(())
            } else {
                Err("macOS rejected the notification request".to_owned())
            };
            let _ = sender.send(result);
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&callback));
        if let Err(error) = receiver
            .recv_timeout(NATIVE_CALLBACK_TIMEOUT)
            .map_err(|_| "macOS notification delivery timed out".to_owned())?
        {
            routes().lock().unwrap().take(&identifier);
            remove_persisted_route(&identifier);
            return Err(error);
        }
        Ok(NotificationReceipt {
            id: NEXT_RECEIPT.fetch_add(1, Ordering::Relaxed),
            actionable: request_action,
        })
    }
}

/// An all-`NSString` `userInfo` dictionary, built from pairs so keys and
/// values cannot drift out of correspondence.
fn string_dictionary(entries: &[(&str, &str)]) -> Retained<NSDictionary> {
    let keys: Vec<Retained<NSString>> = entries
        .iter()
        .map(|(key, _)| NSString::from_str(key))
        .collect();
    let values: Vec<Retained<NSString>> = entries
        .iter()
        .map(|(_, value)| NSString::from_str(value))
        .collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|key| &**key).collect();
    let value_refs: Vec<&NSString> = values.iter().map(|value| &**value).collect();
    // SAFETY: NSDictionary's generic parameters are Rust-side type information
    // only; Objective-C exposes userInfo as untyped.
    unsafe { Retained::cast_unchecked(NSDictionary::from_slices(&key_refs, &value_refs)) }
}

fn route_filename(id: &str) -> Option<CString> {
    Uuid::parse_str(id)
        .ok()
        .filter(|uuid| uuid.to_string() == id)
        .and_then(|_| CString::new(format!("{id}.json")).ok())
}

fn open_route_directory(parent: &Path) -> Result<File, String> {
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let parent = CString::new(parent.as_os_str().as_bytes())
        .map_err(|_| "notification data path contains NUL".to_owned())?;
    let parent_fd = unsafe {
        libc::open(
            parent.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if parent_fd < 0 {
        return Err("notification data directory is unavailable or unsafe".into());
    }
    let parent = unsafe { File::from_raw_fd(parent_fd) };
    let leaf = c"notification-routes";
    let created = unsafe { libc::mkdirat(parent.as_raw_fd(), leaf.as_ptr(), 0o700) };
    if created < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists {
        return Err("failed to create notification route directory".into());
    }
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            leaf.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err("notification route directory is unavailable or unsafe".into());
    }
    let directory = unsafe { File::from_raw_fd(fd) };
    let metadata = directory.metadata().map_err(|error| error.to_string())?;
    if !metadata.file_type().is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err("notification route directory is not privately owned".into());
    }
    if unsafe { libc::fchmod(directory.as_raw_fd(), 0o700) } < 0 {
        return Err("failed to secure notification route directory".into());
    }
    Ok(directory)
}

fn persist_route(directory: &File, id: &str, route: &NotificationRoute) -> Result<(), String> {
    let destination = route_filename(id).ok_or_else(|| "invalid route token".to_owned())?;
    let temporary = CString::new(format!(".{id}.{}.tmp", Uuid::new_v4()))
        .map_err(|_| "invalid temporary route token".to_owned())?;
    let bytes =
        serde_json::to_vec(route).map_err(|_| "notification route is invalid".to_owned())?;
    if bytes.len() > 16 * 1024 {
        return Err("notification route exceeds the storage limit".to_owned());
    }
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            temporary.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err("failed to create notification route".into());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        if unsafe {
            libc::renameat(
                directory.as_raw_fd(),
                temporary.as_ptr(),
                directory.as_raw_fd(),
                destination.as_ptr(),
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        directory.sync_all()?;
        Ok::<_, std::io::Error>(())
    })();
    if result.is_err() {
        unsafe { libc::unlinkat(directory.as_raw_fd(), temporary.as_ptr(), 0) };
        return Err("failed to persist notification route".to_owned());
    }
    Ok(())
}

fn notification_route_token(user_info: Retained<NSDictionary>, identifier: &str) -> bool {
    notification_string(&user_info, "adeRouteSchema").as_deref() == Some(ROUTE_SCHEMA)
        && notification_string(&user_info, "adeRouteToken").as_deref() == Some(identifier)
        && Uuid::parse_str(identifier).is_ok()
}

fn notification_string(user_info: &NSDictionary, key: &str) -> Option<String> {
    let key = NSString::from_str(key);
    let key: &AnyObject = key.as_ref();
    user_info
        .objectForKey(key)?
        .downcast::<NSString>()
        .ok()
        .map(|value| value.to_string())
}

fn load_persisted_route(id: &str) -> Option<NotificationRoute> {
    load_route_from(ROUTE_DIRECTORY.get()?, id)
}

fn load_route_from(directory: &File, id: &str) -> Option<NotificationRoute> {
    let name = route_filename(id)?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata().ok()?;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.len() > 16 * 1024
    {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes).ok()?;
    if bytes.len() > 16 * 1024 {
        return None;
    }
    let route = serde_json::from_slice(&bytes).ok()?;
    unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
    Some(route)
}

fn remove_persisted_route(id: &str) {
    if let (Some(directory), Some(name)) = (ROUTE_DIRECTORY.get(), route_filename(id)) {
        unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
    }
}

fn ensure_authorized(center: &UNUserNotificationCenter) -> Result<(), String> {
    let status = notification_status(center)?;
    if status == UNAuthorizationStatus::NotDetermined {
        let (sender, receiver) = mpsc::sync_channel(1);
        let callback = RcBlock::new(move |granted: objc2::runtime::Bool, error: *mut NSError| {
            let _ = sender.send((granted.as_bool(), error.is_null()));
        });
        // Sound as well as Alert. Asking for Alert alone means a granted
        // notification is silent forever, and there is no second prompt: the
        // options are fixed at the first request for the life of the install.
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &callback,
        );
        let (granted, no_error) = receiver
            .recv_timeout(AUTHORIZATION_PROMPT_TIMEOUT)
            .map_err(|_| "macOS notification permission request timed out".to_owned())?;
        if !granted || !no_error {
            return Err("macOS notification permission was denied".into());
        }
        return Ok(());
    }
    if matches!(
        status,
        UNAuthorizationStatus::Authorized
            | UNAuthorizationStatus::Provisional
            | UNAuthorizationStatus::Ephemeral
    ) {
        Ok(())
    } else {
        Err("macOS notification permission is denied; enable it in System Settings".into())
    }
}

/// The framework's status, in the vocabulary the Settings panel renders.
fn authorization_status_name(status: UNAuthorizationStatus) -> &'static str {
    match status {
        UNAuthorizationStatus::NotDetermined => "notDetermined",
        UNAuthorizationStatus::Denied => "denied",
        UNAuthorizationStatus::Authorized => "authorized",
        // Provisional and Ephemeral both mean "delivered quietly, nobody said
        // yes"; the difference does not change what the user would do next.
        UNAuthorizationStatus::Provisional | UNAuthorizationStatus::Ephemeral => "provisional",
        _ => "unsupported",
    }
}

fn notification_status(center: &UNUserNotificationCenter) -> Result<UNAuthorizationStatus, String> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let callback = RcBlock::new(move |settings: std::ptr::NonNull<UNNotificationSettings>| {
        let settings = unsafe { settings.as_ref() };
        let _ = sender.send(settings.authorizationStatus());
    });
    center.getNotificationSettingsWithCompletionHandler(&callback);
    receiver
        .recv_timeout(NATIVE_CALLBACK_TIMEOUT)
        .map_err(|_| "macOS notification settings query timed out".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn route(id: &str) -> NotificationRoute {
        NotificationRoute {
            host_profile: "local".into(),
            server_identity: "server".into(),
            session_id: "$1".into(),
            session_name: "work".into(),
            window_id: "@1".into(),
            window_name: "agent".into(),
            pane_id: "%1".into(),
            agent_id: id.into(),
            attention_generation: u64::MAX,
        }
    }

    #[test]
    fn pending_routes_are_bounded_and_consumed_exactly_once() {
        let mut pending = PendingRoutes::default();
        for index in 0..=MAX_PENDING_ROUTES {
            pending.insert(index.to_string(), route(&index.to_string()));
        }
        assert_eq!(pending.entries.len(), MAX_PENDING_ROUTES);
        assert!(pending.take("0").is_none());
        assert_eq!(pending.take("1").unwrap().agent_id, "1");
        assert!(pending.take("1").is_none());
    }

    #[test]
    fn authorization_status_reads_as_one_of_the_five_words_the_ui_knows() {
        assert_eq!(
            authorization_status_name(UNAuthorizationStatus::NotDetermined),
            "notDetermined"
        );
        assert_eq!(
            authorization_status_name(UNAuthorizationStatus::Denied),
            "denied"
        );
        assert_eq!(
            authorization_status_name(UNAuthorizationStatus::Authorized),
            "authorized"
        );
        assert_eq!(
            authorization_status_name(UNAuthorizationStatus::Provisional),
            "provisional"
        );
        assert_eq!(
            authorization_status_name(UNAuthorizationStatus::Ephemeral),
            "provisional"
        );
        // A status this build has never heard of is reported as such rather
        // than being rounded down to "denied", which would tell the user to go
        // fix a setting that is not the problem.
        assert_eq!(
            authorization_status_name(UNAuthorizationStatus(99)),
            "unsupported"
        );
        // And every one of them is a word the frontend has a sentence for.
        for status in [
            UNAuthorizationStatus::NotDetermined,
            UNAuthorizationStatus::Denied,
            UNAuthorizationStatus::Authorized,
            UNAuthorizationStatus::Provisional,
            UNAuthorizationStatus::Ephemeral,
            UNAuthorizationStatus(99),
        ] {
            let name = authorization_status_name(status);
            assert!(
                crate::notifications::PERMISSION_STATUSES.contains(&name),
                "{name} is not in the shared permission vocabulary"
            );
        }
    }

    #[test]
    fn foreground_presentation_shows_everything_except_what_the_frontend_suppressed() {
        // The frontend said the user is looking at this pane, so the app is
        // already representing the attention itself.
        assert_eq!(
            foreground_presentation(
                false,
                &string_dictionary(&[(FOREGROUND_KEY, FOREGROUND_SUPPRESS)])
            ),
            UNNotificationPresentationOptions::empty()
        );
        // Anything else is presented — including a payload that says nothing,
        // because total suppression is the defect this reverses and a missing
        // field must not quietly reinstate it.
        assert_eq!(
            foreground_presentation(false, &string_dictionary(&[])),
            UNNotificationPresentationOptions::Banner
        );
        assert_eq!(
            foreground_presentation(false, &string_dictionary(&[(FOREGROUND_KEY, "present")])),
            UNNotificationPresentationOptions::Banner
        );
    }

    #[test]
    fn a_notification_that_carries_a_sound_is_presented_with_one() {
        // Read off the content, so the banner and the sound cannot disagree
        // with what was actually posted. The test notification is the only
        // thing that carries one.
        let options = foreground_presentation(true, &string_dictionary(&[]));
        assert!(options.contains(UNNotificationPresentationOptions::Banner));
        assert!(options.contains(UNNotificationPresentationOptions::Sound));
    }

    #[test]
    fn actionable_route_is_private_durable_and_consumed() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = open_route_directory(temporary.path()).unwrap();
        let id = Uuid::new_v4().to_string();
        let expected = route("durable");
        persist_route(&directory, &id, &expected).unwrap();
        let path = temporary
            .path()
            .join("notification-routes")
            .join(format!("{id}.json"));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(load_route_from(&directory, &id), Some(expected));
        assert!(!path.exists());
        assert!(route_filename("../../escape").is_none());
    }

    #[test]
    fn route_directory_rejects_a_preseeded_symlink_without_chmodding_its_target() {
        let temporary = tempfile::tempdir().unwrap();
        let foreign = temporary.path().join("foreign");
        fs::create_dir(&foreign).unwrap();
        fs::set_permissions(&foreign, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&foreign, temporary.path().join("notification-routes")).unwrap();
        assert!(open_route_directory(temporary.path()).is_err());
        assert_eq!(
            fs::metadata(foreign).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
