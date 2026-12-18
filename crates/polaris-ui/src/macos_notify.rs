use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DesktopNotificationPayload {
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub bounce_dock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotificationTarget {
    Task(String),
    AutonomousItem(String),
}

impl DesktopNotificationPayload {
    pub(crate) fn target(&self) -> Option<NotificationTarget> {
        if let Some(task_id) = self
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && !id.contains(':'))
        {
            return Some(NotificationTarget::Task(task_id.to_string()));
        }
        if let Some(item_id) = self
            .item_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty() && !id.contains(':'))
        {
            return Some(NotificationTarget::AutonomousItem(item_id.to_string()));
        }
        None
    }
}

pub(crate) fn encode_identifier(target: Option<&NotificationTarget>, seq: u64) -> String {
    match target {
        Some(NotificationTarget::Task(id)) => format!("polaris:task:{id}:{seq}"),
        Some(NotificationTarget::AutonomousItem(id)) => format!("polaris:item:{id}:{seq}"),
        None => format!("polaris:notice:{seq}"),
    }
}

pub(crate) fn decode_identifier(identifier: &str) -> Option<NotificationTarget> {
    let mut parts = identifier.split(':');
    if parts.next()? != "polaris" {
        return None;
    }
    let kind = parts.next()?;
    let id = parts.next()?.trim();
    if id.is_empty() {
        return None;
    }
    match kind {
        "task" => Some(NotificationTarget::Task(id.to_string())),
        "item" => Some(NotificationTarget::AutonomousItem(id.to_string())),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::OnceLock;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, ProtocolObject};
    use objc2::{define_class, msg_send, AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSRequestUserAttentionType};
    use objc2_foundation::{NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
        UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
        UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };
    use tao::event_loop::EventLoopProxy;
    use tracing::{debug, warn};

    use super::{decode_identifier, encode_identifier, DesktopNotificationPayload};
    use crate::DesktopEvent;

    static NEXT_NOTIFICATION_SEQ: AtomicU64 = AtomicU64::new(1);
    static AUTH_REQUESTED: AtomicBool = AtomicBool::new(false);
    static CLICK_PROXY: OnceLock<EventLoopProxy<DesktopEvent>> = OnceLock::new();
    // UNUserNotificationCenter holds a weak reference to its delegate; retain it for app lifetime.
    static DELEGATE_GUARD: OnceLock<usize> = OnceLock::new();

    struct DelegateIvars;

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "PolarisUserNotificationDelegate"]
        #[ivars = DelegateIvars]
        struct NotificationDelegate;

        unsafe impl NSObjectProtocol for NotificationDelegate {}

        unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                let options = UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List;
                completion_handler.call((options,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive_response(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                completion_handler: &block2::DynBlock<dyn Fn()>,
            ) {
                let identifier = response.notification().request().identifier().to_string();
                if let Some(target) = decode_identifier(&identifier) {
                    if let Some(proxy) = CLICK_PROXY.get() {
                        let _ = proxy.send_event(DesktopEvent::NotificationClicked(target));
                    }
                }
                completion_handler.call(());
            }
        }
    );

    impl NotificationDelegate {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(DelegateIvars);
            unsafe { msg_send![super(this), init] }
        }
    }

    fn has_app_bundle() -> bool {
        let bundle = NSBundle::mainBundle();
        bundle.bundleIdentifier().is_some()
            && bundle.bundlePath().to_string().ends_with(".app")
    }

    pub(crate) fn install(proxy: EventLoopProxy<DesktopEvent>) {
        let _ = CLICK_PROXY.set(proxy);
        if !has_app_bundle() {
            debug!("skipping UNUserNotificationCenter setup outside .app bundle");
            return;
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        DELEGATE_GUARD.get_or_init(|| {
            let delegate = NotificationDelegate::new();
            let proto: &ProtocolObject<dyn UNUserNotificationCenterDelegate> =
                ProtocolObject::from_ref(&*delegate);
            center.setDelegate(Some(proto));
            Retained::into_raw(delegate) as usize
        });
    }

    pub(crate) fn deliver(payload: &DesktopNotificationPayload) {
        let Some(main_thread) = MainThreadMarker::new() else {
            warn!("desktop notification invoked off main thread");
            return;
        };

        if payload.bounce_dock {
            let app = NSApplication::sharedApplication(main_thread);
            if !app.isActive() {
                let _ = app.requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
            }
        }

        let title = payload.title.trim();
        let body = payload.body.trim();
        if title.is_empty() && body.is_empty() {
            return;
        }
        if !has_app_bundle() {
            debug!("skipping native macOS notification banner outside .app bundle");
            return;
        }

        let center = UNUserNotificationCenter::currentNotificationCenter();
        let seq = NEXT_NOTIFICATION_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = encode_identifier(payload.target().as_ref(), seq);
        let title_str = title.to_string();
        let body_str = body.to_string();

        if !AUTH_REQUESTED.swap(true, Ordering::AcqRel) {
            let center_clone = center.clone();
            let options = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Badge;
            let handler = RcBlock::new(move |granted: Bool, error: *mut NSError| {
                if !error.is_null() {
                    let err = unsafe { &*error };
                    warn!(error = %err.localizedDescription(), "macOS notification authorization failed");
                    return;
                }
                if granted.as_bool() {
                    enqueue_request(&center_clone, &id, &title_str, &body_str);
                } else {
                    debug!("macOS notification authorization not granted");
                }
            });
            center.requestAuthorizationWithOptions_completionHandler(options, &handler);
        } else {
            enqueue_request(&center, &id, &title_str, &body_str);
        }
    }

    fn enqueue_request(center: &UNUserNotificationCenter, id: &str, title: &str, body: &str) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        if !body.is_empty() {
            content.setBody(&NSString::from_str(body));
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(id),
            &content,
            None,
        );
        let completion = RcBlock::new(move |error: *mut NSError| {
            if !error.is_null() {
                let err = unsafe { &*error };
                warn!(error = %err.localizedDescription(), "failed to schedule macOS notification");
            }
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&completion));
    }
}

#[cfg(target_os = "macos")]
pub(crate) use macos::{deliver, install};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_task_and_autonomous_notification_identifiers() {
        let task_id = encode_identifier(
            Some(&NotificationTarget::Task("task-123".into())),
            7,
        );
        assert_eq!(task_id, "polaris:task:task-123:7");
        assert_eq!(
            decode_identifier(&task_id),
            Some(NotificationTarget::Task("task-123".into()))
        );

        let item_id = encode_identifier(
            Some(&NotificationTarget::AutonomousItem("item-456".into())),
            9,
        );
        assert_eq!(item_id, "polaris:item:item-456:9");
        assert_eq!(
            decode_identifier(&item_id),
            Some(NotificationTarget::AutonomousItem("item-456".into()))
        );

        let generic = encode_identifier(None, 11);
        assert_eq!(generic, "polaris:notice:11");
        assert_eq!(decode_identifier(&generic), None);
        assert_eq!(decode_identifier("other:task:abc:1"), None);
    }

    #[test]
    fn parses_desktop_notification_ipc_payload_and_prioritizes_valid_target() {
        let parsed: DesktopNotificationPayload = serde_json::from_str(
            r#"{"title":"Task done","body":"All checks green","taskId":"abc-1","bounceDock":true}"#,
        )
        .unwrap();
        assert_eq!(parsed.title, "Task done");
        assert_eq!(parsed.body, "All checks green");
        assert!(parsed.bounce_dock);
        assert_eq!(
            parsed.target(),
            Some(NotificationTarget::Task("abc-1".into()))
        );

        let invalid_colon: DesktopNotificationPayload = serde_json::from_str(
            r#"{"title":"Bad","taskId":"a:b","itemId":"item-9"}"#,
        )
        .unwrap();
        assert_eq!(
            invalid_colon.target(),
            Some(NotificationTarget::AutonomousItem("item-9".into()))
        );
    }
}
