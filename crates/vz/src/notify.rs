//! The guest's notifications as the Mac's, through `UNUserNotificationCenter`.

use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use hypervisor_core::protocol::Notification;
use objc2::runtime::Bool;
use objc2_foundation::{NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest,
    UNUserNotificationCenter,
};

/// Shows `notification` in the Mac's Notification Center: the summary as title, the application
/// as subtitle. The first call asks the owner for permission; until it is given, notifications
/// are dropped.
pub fn notify(notification: &Notification) {
    static ASKED: Once = Once::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let center = UNUserNotificationCenter::currentNotificationCenter();
    ASKED.call_once(|| {
        let answered = RcBlock::new(|granted: Bool, _error: *mut NSError| {
            if !granted.as_bool() {
                eprintln!("notifications are not allowed");
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &answered,
        );
    });
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&notification.summary));
    content.setSubtitle(&NSString::from_str(&notification.app));
    content.setBody(&NSString::from_str(&notification.body));
    let identifier = format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(&identifier),
        &content,
        None,
    );
    center.addNotificationRequest_withCompletionHandler(&request, None);
}
