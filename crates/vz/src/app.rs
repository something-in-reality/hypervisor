//! The app: its menus, its icon in the Dock, and its end.
#![expect(
    unsafe_code,
    reason = "AppKit calls on the main thread, and a subclass of NSObject without `Drop`"
)]

use std::cell::Cell;
use std::thread;

use dispatch2::{DispatchQueue, MainThreadBound};
use hypervisor_core::log;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSControlStateValueOn, NSEvent, NSEventModifierFlags, NSMenu,
    NSMenuDelegate, NSMenuItem,
};
use objc2_core_foundation::{CFString, CFUserNotification, kCFUserNotificationCautionAlertLevel};
use objc2_foundation::{NSObject, NSObjectNSDelayedPerforming, NSObjectProtocol, NSString};

use crate::display::{Screens, Unopened};

/// What the app asks of its owner.
pub struct App {
    /// The guest that this process runs.
    pub guest: String,
    /// Every guest, and whether it runs.
    pub guests: Box<dyn Fn() -> Vec<(String, bool)>>,
    /// Shows a guest that another process runs, or that is off.
    pub show: Box<dyn Fn(&str)>,
    /// The user or macOS asks the app to quit. macOS waits until the body of [`run`] has returned.
    pub quit: Box<dyn Fn()>,
}

/// Runs the app on the main thread and `body` on another, with the guest's displays, all closed.
/// The process ends when `body` returns.
pub fn run(app: App, body: impl FnOnce(Screens) + Send + 'static) -> ! {
    let mtm = MainThreadMarker::new().expect("the app runs on the main thread");
    let application = NSApplication::sharedApplication(mtm);
    let screens = Screens::new(&app.guest);
    application.setActivationPolicy(match screens.offscreen() {
        true => NSApplicationActivationPolicy::Accessory,
        false => NSApplicationActivationPolicy::Regular,
    });
    application.disableRelaunchOnLogin();
    if (app.guests)().len() > 1 {
        let guest = NSString::from_str(&app.guest);
        application.dockTile().setBadgeLabel(Some(&guest));
    }
    let delegate = AppDelegate::new(mtm, app, screens.clone());
    application.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    menus(mtm, &application, &delegate);
    // Each move of the pointer reaches the guest.
    NSEvent::setMouseCoalescingEnabled(false);
    crate::display::monitor_keys();
    let end = End(Some(MainThreadBound::new(delegate, mtm)));
    thread::spawn(move || {
        let _end = end;
        body(screens);
    });
    application.run();
    unreachable!("`terminate:` ends the process")
}

/// Asks the app to quit, as its menu does.
pub fn quit() {
    // `terminate:` runs its own loop until the guest is off, which must not be inside the main
    // queue's work: that queue would then stand still.
    DispatchQueue::main().exec_async(|| {
        let mtm = MainThreadMarker::new().expect("the main queue is the main thread's");
        let application = NSApplication::sharedApplication(mtm);
        // The application implements `terminate:`.
        unsafe {
            application.performSelector_withObject_afterDelay(sel!(terminate:), None, 0.0);
        }
    });
}

/// Shows `message` to the user until they close it, which nothing waits for: macOS shows it, not the app.
pub fn alert(message: &str) {
    if crate::scratch() {
        return;
    }
    let [title, message, close] = ["Hypervisor", message, "OK"].map(CFString::from_str);
    let error = CFUserNotification::display_notice(
        0.0,
        kCFUserNotificationCautionAlertLevel,
        None,
        None,
        None,
        Some(&title),
        Some(&message),
        Some(&close),
    );
    if error != 0 {
        log!("macOS does not show an alert: error {error}");
    }
}

/// Brings the app in front of the others.
pub(crate) fn activate(application: &NSApplication) {
    #[expect(
        deprecated,
        reason = "`activate` waits for the active app to yield, and a request from the command has \
                  no such app"
    )]
    application.activateIgnoringOtherApps(true);
}

/// Ends the process when the body is over.
struct End(Option<MainThreadBound<Retained<AppDelegate>>>);

impl Drop for End {
    fn drop(&mut self) {
        let delegate = self.0.take();
        DispatchQueue::main().exec_async(move || {
            let mtm = MainThreadMarker::new().expect("the main queue is the main thread's");
            let Some(delegate) = delegate else { return };
            let ivars = delegate.get(mtm).ivars();
            ivars.over.set(true);
            match ivars.asked.get() {
                true => {
                    NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(true)
                }
                false => quit(),
            }
        });
    }
}

struct Ivars {
    app: App,
    screens: Screens,
    /// Whether the app was asked to quit.
    asked: Cell<bool>,
    /// Whether the body of [`run`] has returned.
    over: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        /// The Dock's icon was clicked, or the app was opened again.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _: &NSApplication, _visible: bool) -> bool {
            let shown = self.ivars().screens.any_open();
            if !shown {
                self.open();
            }
            shown
        }

        #[unsafe(method_id(applicationDockMenu:))]
        fn dock_menu(&self, _: &NSApplication) -> Option<Retained<NSMenu>> {
            let menu = NSMenu::new(self.mtm());
            self.fill(&menu);
            Some(menu)
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            let ivars = self.ivars();
            if ivars.over.get() {
                return NSApplicationTerminateReply::TerminateNow;
            }
            ivars.asked.set(true);
            (ivars.app.quit)();
            NSApplicationTerminateReply::TerminateLater
        }
    }

    unsafe impl NSMenuDelegate for AppDelegate {
        /// The guests' menu is about to open.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            menu.removeAllItems();
            self.fill(menu);
        }
    }

    impl AppDelegate {
        #[unsafe(method(newDisplay:))]
        fn new_display(&self, _: Option<&AnyObject>) {
            self.open();
        }

        #[unsafe(method(showGuest:))]
        fn show_guest(&self, item: &NSMenuItem) {
            let Ivars { app, screens, .. } = self.ivars();
            let guest = item.title().to_string();
            match guest == app.guest {
                true => opened(screens.show()),
                false => (app.show)(&guest),
            }
        }
    }
);

const COMMAND: NSEventModifierFlags = NSEventModifierFlags::Command;

impl AppDelegate {
    fn new(mtm: MainThreadMarker, app: App, screens: Screens) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            app,
            screens,
            asked: Cell::new(false),
            over: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn open(&self) {
        opened(self.ivars().screens.open().map(drop));
    }

    /// Adds the items of the guests' menu: a new display of this guest, and every guest, with a
    /// check mark if it runs.
    fn fill(&self, menu: &NSMenu) {
        self.item(menu, "New Display", sel!(newDisplay:), "n", COMMAND);
        menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
        for (guest, runs) in (self.ivars().app.guests)() {
            let item = self.item(menu, &guest, sel!(showGuest:), "", COMMAND);
            if runs {
                item.setState(NSControlStateValueOn);
            }
        }
    }

    /// Adds an item to `menu` whose `action` this delegate implements.
    fn item(
        &self,
        menu: &NSMenu,
        title: &str,
        action: Sel,
        key: &str,
        modifiers: NSEventModifierFlags,
    ) -> Retained<NSMenuItem> {
        let item = add(menu, title, action, key, modifiers);
        unsafe { item.setTarget(Some(self)) };
        item
    }
}

/// Tells the user why a display did not open.
fn opened(opened: Result<(), Unopened>) {
    if let Err(error) = opened {
        alert(&error.to_string());
    }
}

/// Adds an item to `menu` whose `action` the key window or the application implements.
fn add(
    menu: &NSMenu,
    title: &str,
    action: Sel,
    key: &str,
    modifiers: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    let (title, key) = (NSString::from_str(title), NSString::from_str(key));
    let item = unsafe { menu.addItemWithTitle_action_keyEquivalent(&title, Some(action), &key) };
    item.setKeyEquivalentModifierMask(modifiers);
    item
}

fn menus(mtm: MainThreadMarker, application: &NSApplication, delegate: &AppDelegate) {
    let bar = NSMenu::new(mtm);
    let menu = |title: &str| {
        let title = NSString::from_str(title);
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &title);
        let item = NSMenuItem::new(mtm);
        item.setSubmenu(Some(&menu));
        bar.addItem(&item);
        menu
    };
    let option = NSEventModifierFlags::Option | COMMAND;

    let app = menu("Hypervisor");
    add(&app, "Hide Hypervisor", sel!(hide:), "h", COMMAND);
    add(
        &app,
        "Hide Others",
        sel!(hideOtherApplications:),
        "h",
        option,
    );
    add(&app, "Show All", sel!(unhideAllApplications:), "", COMMAND);
    app.addItem(&NSMenuItem::separatorItem(mtm));
    add(&app, "Quit Hypervisor", sel!(terminate:), "q", COMMAND);

    let guests = menu("Guest");
    guests.setDelegate(Some(ProtocolObject::from_ref(delegate)));

    let window = menu("Window");
    add(&window, "Close", sel!(performClose:), "", COMMAND);
    add(&window, "Minimize", sel!(performMiniaturize:), "", COMMAND);
    add(
        &window,
        "Enter Full Screen",
        sel!(toggleFullScreen:),
        "f",
        NSEventModifierFlags::Control | COMMAND,
    );
    application.setWindowsMenu(Some(&window));
    application.setMainMenu(Some(&bar));
}
