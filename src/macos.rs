// AppKit integration that winit doesn't offer: files and nvright:// links
// opened from the Finder or the Dock, Quit going through Neovim, and the menu bar.
//
// winit owns the NSApplication delegate, so the methods are added to its class
// at runtime, as winit itself does for `sendEvent:`.

use std::ffi::CStr;
use std::sync::{Mutex, OnceLock};

use objc2::ffi;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::sel;
use objc2_app_kit::{
    NSApplication, NSApplicationTerminateReply, NSEventModifierFlags, NSMenu, NSMenuItem,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSString, NSURL, NSUserDefaults, ns_string};
use winit::event_loop::EventLoopProxy;

use crate::app::UserEvent;
use crate::os_events::{MenuAction, parse_url};

static PROXY: OnceLock<Mutex<EventLoopProxy<UserEvent>>> = OnceLock::new();

fn send(event: UserEvent) {
    if let Some(proxy) = PROXY.get()
        && let Ok(proxy) = proxy.lock()
    {
        let _ = proxy.send_event(event);
    }
}

// Call after the event loop is built and before it runs, so files that launch
// the app reach it too.
pub fn install(proxy: EventLoopProxy<UserEvent>) {
    let _ = PROXY.set(Mutex::new(proxy));
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(class) = AnyClass::get("WinitApplicationDelegate") else {
        log::warn!("winit's application delegate not found: no Open With, Quit goes unasked");
        return;
    };
    type OpenUrls = extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSArray<NSURL>);
    type ShouldTerminate = extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize;
    type Action = extern "C" fn(*mut AnyObject, Sel, *mut AnyObject);
    unsafe {
        add_method(
            class,
            sel!(application:openURLs:),
            std::mem::transmute::<OpenUrls, Imp>(open_urls),
            c"v@:@@",
        );
        add_method(
            class,
            sel!(applicationShouldTerminate:),
            std::mem::transmute::<ShouldTerminate, Imp>(should_terminate),
            c"Q@:@",
        );
        add_method(
            class,
            sel!(nvrightMenu:),
            std::mem::transmute::<Action, Imp>(menu_action),
            c"v@:@",
        );
    }
    // AppKit looks at what the delegate answers to when it is set: set it again.
    let app = NSApplication::sharedApplication(mtm);
    unsafe {
        if let Some(delegate) = app.delegate() {
            app.setDelegate(None);
            app.setDelegate(Some(&delegate));
        }
    }
    // Edit menus get Emoji & Symbols and Dictation. They insert text without
    // composing it first, which winit drops, so they would do nothing.
    let defaults = unsafe { NSUserDefaults::standardUserDefaults() };
    for key in [
        ns_string!("NSDisabledCharacterPaletteMenuItem"),
        ns_string!("NSDisabledDictationMenuItem"),
    ] {
        unsafe { defaults.setBool_forKey(true, key) };
    }
}

unsafe fn add_method(class: &AnyClass, sel: Sel, imp: Imp, types: &CStr) {
    let added = unsafe {
        ffi::class_addMethod(
            class as *const AnyClass as *mut ffi::objc_class,
            sel.as_ptr(),
            Some(imp),
            types.as_ptr(),
        )
    };
    if !added {
        log::warn!("could not add {sel} to winit's application delegate");
    }
}

extern "C" fn open_urls(_: *mut AnyObject, _: Sel, _: *mut AnyObject, urls: *mut NSArray<NSURL>) {
    let Some(urls) = (unsafe { urls.as_ref() }) else {
        return;
    };
    let requests: Vec<_> = urls
        .iter()
        .filter_map(|url| unsafe { url.absoluteString() })
        .filter_map(|url| {
            let url = url.to_string();
            let request = parse_url(&url);
            if request.is_none() {
                log::warn!("cannot open {url}");
            }
            request
        })
        .collect();
    if !requests.is_empty() {
        send(UserEvent::Open(requests));
    }
}

// Quit from the menu, the Dock or logout: ask Neovim (`:confirm qa`) instead.
// nvright exits once Neovim does.
extern "C" fn should_terminate(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> usize {
    send(UserEvent::Quit);
    NSApplicationTerminateReply::NSTerminateCancel.0
}

extern "C" fn menu_action(_: *mut AnyObject, _: Sel, sender: *mut AnyObject) {
    let Some(item) = (unsafe { sender.cast::<NSMenuItem>().as_ref() }) else {
        return;
    };
    let tag = unsafe { item.tag() };
    if let Some(&(_, _, _, Item::Ours(action))) = usize::try_from(tag).ok().and_then(|i| ITEMS.get(i)) {
        send(UserEvent::Menu(action));
    }
}

#[derive(Clone, Copy)]
enum Item {
    Ours(MenuAction),
    // A standard AppKit action, handled by the window or the application.
    AppKit(&'static str),
    Separator,
    Services,
}

const CMD: u8 = 1;
const SHIFT: u8 = 2;
const OPTION: u8 = 4;
const CTRL: u8 = 8;

// (menu, title, key equivalent with modifiers, action). The index is the item's tag.
const ITEMS: &[(&str, &str, (&str, u8), Item)] = &[
    ("nvright", "About nvright", ("", 0), Item::AppKit("orderFrontStandardAboutPanel:")),
    ("nvright", "", ("", 0), Item::Separator),
    ("nvright", "Settings…", (",", CMD), Item::Ours(MenuAction::Settings)),
    ("nvright", "", ("", 0), Item::Separator),
    ("nvright", "Services", ("", 0), Item::Services),
    ("nvright", "", ("", 0), Item::Separator),
    ("nvright", "Hide nvright", ("h", CMD), Item::AppKit("hide:")),
    ("nvright", "Hide Others", ("h", CMD | OPTION), Item::AppKit("hideOtherApplications:")),
    ("nvright", "Show All", ("", 0), Item::AppKit("unhideAllApplications:")),
    ("nvright", "", ("", 0), Item::Separator),
    ("nvright", "Quit nvright", ("q", CMD), Item::AppKit("terminate:")),
    ("File", "New Window", ("n", CMD), Item::Ours(MenuAction::NewWindow)),
    ("File", "", ("", 0), Item::Separator),
    ("File", "Save", ("s", CMD), Item::Ours(MenuAction::Keys("<D-s>"))),
    ("Edit", "Undo", ("z", CMD), Item::Ours(MenuAction::Keys("<D-z>"))),
    ("Edit", "Redo", ("z", CMD | SHIFT), Item::Ours(MenuAction::Keys("<D-Z>"))),
    ("Edit", "", ("", 0), Item::Separator),
    ("Edit", "Cut", ("x", CMD), Item::Ours(MenuAction::Keys("<D-x>"))),
    ("Edit", "Copy", ("c", CMD), Item::Ours(MenuAction::Keys("<D-c>"))),
    ("Edit", "Paste", ("v", CMD), Item::Ours(MenuAction::Paste)),
    ("Edit", "Select All", ("a", CMD), Item::Ours(MenuAction::Keys("<D-a>"))),
    ("View", "Markdown Preview", ("m", CMD | SHIFT), Item::Ours(MenuAction::Preview)),
    ("View", "", ("", 0), Item::Separator),
    ("View", "Actual Size", ("0", CMD), Item::Ours(MenuAction::ZoomReset)),
    ("View", "Zoom In", ("=", CMD), Item::Ours(MenuAction::ZoomIn)),
    ("View", "Zoom Out", ("-", CMD), Item::Ours(MenuAction::ZoomOut)),
    ("Window", "Minimize", ("m", CMD), Item::AppKit("performMiniaturize:")),
    ("Window", "Zoom", ("", 0), Item::AppKit("performZoom:")),
    ("Window", "Enter Full Screen", ("f", CMD | CTRL), Item::AppKit("toggleFullScreen:")),
    ("Window", "", ("", 0), Item::Separator),
    ("Window", "Bring All to Front", ("", 0), Item::AppKit("arrangeInFront:")),
];

// Builds the menu bar. Call once the app has finished launching.
pub fn set_menu() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let bar = NSMenu::new(mtm);
    let mut current: Option<(&str, Retained<NSMenu>)> = None;
    for (tag, &(menu_name, title, (key, mods), item)) in ITEMS.iter().enumerate() {
        if current.as_ref().is_none_or(|(name, _)| *name != menu_name) {
            let menu = unsafe { NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(menu_name)) };
            let holder = NSMenuItem::new(mtm);
            holder.setSubmenu(Some(&menu));
            bar.addItem(&holder);
            if menu_name == "Window" {
                unsafe { app.setWindowsMenu(Some(&menu)) };
            }
            current = Some((menu_name, menu));
        }
        let menu = &current.as_ref().unwrap().1;
        let entry = match item {
            Item::Separator => NSMenuItem::separatorItem(mtm),
            Item::Services => {
                let services = NSMenu::new(mtm);
                let entry = menu_item(mtm, title, None, "");
                entry.setSubmenu(Some(&services));
                unsafe { app.setServicesMenu(Some(&services)) };
                entry
            }
            Item::AppKit(action) => menu_item(mtm, title, Some(Sel::register(action)), key),
            Item::Ours(_) => {
                let entry = menu_item(mtm, title, Some(sel!(nvrightMenu:)), key);
                unsafe { entry.setTag(tag as isize) };
                entry
            }
        };
        if !key.is_empty() {
            entry.setKeyEquivalentModifierMask(modifier_flags(mods));
        }
        menu.addItem(&entry);
    }
    app.setMainMenu(Some(&bar));
}

fn menu_item(mtm: MainThreadMarker, title: &str, action: Option<Sel>, key: &str) -> Retained<NSMenuItem> {
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    }
}

fn modifier_flags(mods: u8) -> NSEventModifierFlags {
    let mut flags = NSEventModifierFlags::empty();
    for (bit, flag) in [
        (CMD, NSEventModifierFlags::NSEventModifierFlagCommand),
        (SHIFT, NSEventModifierFlags::NSEventModifierFlagShift),
        (OPTION, NSEventModifierFlags::NSEventModifierFlagOption),
        (CTRL, NSEventModifierFlags::NSEventModifierFlagControl),
    ] {
        if mods & bit != 0 {
            flags |= flag;
        }
    }
    flags
}
