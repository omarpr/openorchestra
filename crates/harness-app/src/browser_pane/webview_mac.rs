//! The browser tab on macOS: a `WKWebView` hosted as a child view of gpui's
//! `NSView`, driven through `objc2`. This is the macOS counterpart of the
//! Windows `WebView2` host in `webview_win.rs`, with the same interface.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Weak as ArcWeak};
use std::time::Instant;

use anyhow::{Context as _, anyhow, bail};
use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, MainThreadBound};
use gpui::{Bounds, Pixels, RenderImage, Window};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, ProtocolObject, Sel};
use objc2::{
    ClassType as _, DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSEvent, NSEventMask, NSEventModifierFlags,
    NSEventType, NSResponder, NSView, NSWindow,
};
use objc2_core_foundation::{CFData, CFRetained, CFType};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGMutablePath,
};
use objc2_foundation::{
    NSBundle, NSDictionary, NSError, NSHTTPURLResponse, NSKeyValueChangeKey,
    NSKeyValueObservingOptions, NSNumber, NSObjectNSKeyValueCoding,
    NSObjectNSKeyValueObserverRegistration, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    NSURL, NSURLRequest, ns_string,
};
use objc2_quartz_core::{CALayer, CAShapeLayer, CATransaction, kCAFillRuleEvenOdd, kCAGravityResize};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationResponse, WKNavigationResponsePolicy, WKNavigationType, WKPreferences,
    WKUIDelegate, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore, WKWindowFeatures,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::{
    APP_CHORDS, DOWNLOAD_UNSUPPORTED, DockSide, Hole, HoleSource, HoleSources, InspectorMove, InspectorPlace, KeyRoute,
    MonitorTarget, NavDecision, NavOrigin, Navigations, NativeEvents, PageMask, PageSizer, SPRITE_PAD_PX,
    SourceFrame, Sprite, decide_download, decide_navigation, decide_new_window, dock_side,
    event_chords, flip_y, holes_in_page, inverted_alpha, is_benign_failure, is_download, mask_changed,
    mask_frame_changed, monitor_target, page_mask, page_sizer, place_of, response_origin, route_key,
    safari_app_name, snap_to_device, sprite_in_page, sprite_layer_rect, user_clicked, user_started,
};
use crate::shortcuts::{Chord, PageEdit, is_app_shortcut, page_edit};

/// The WKWebView properties we observe. All are documented KVO-compliant.
const KVO_KEYS: [&str; 3] = ["title", "URL", "loading"];

/// Tags our KVO registrations so we only ever react to (and remove) our own.
static KVO_TAG: u8 = 0;

fn kvo_context() -> *mut c_void {
    &KVO_TAG as *const u8 as *mut c_void
}

/// The user-agent suffix (see [`safari_app_name`]), from the installed
/// Safari's version, read once.
fn user_agent_app_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let version = NSBundle::bundleWithPath(ns_string!("/Applications/Safari.app"))
            .and_then(|b| b.objectForInfoDictionaryKey(ns_string!("CFBundleShortVersionString")))
            .and_then(|v| v.downcast::<NSString>().ok())
            .map(|v| v.to_string());
        safari_app_name(version.as_deref())
    })
}

/// The private WKPreferences key behind right-click → Inspect Element
/// (see the module docs). KVC finds it through `_setDeveloperExtrasEnabled:`.
const DEVELOPER_EXTRAS_KEY: &str = "developerExtrasEnabled";

/// Whether KVC can set [`DEVELOPER_EXTRAS_KEY`] on `class`'s instances
/// without raising, to a BOOL: KVC's setter search (`set<Key>:`, then
/// `_set<Key>:`) finds a method, and the one it finds takes one BOOL
/// ([`takes_one_bool`]), which KVC unboxes our NSNumber for. The ivar
/// fallback is never relied on, so an unknown key can't reach
/// `setValue:forUndefinedKey:` (which raises `NSUndefinedKeyException`).
fn developer_extras_settable(class: &AnyClass) -> bool {
    [sel!(setDeveloperExtrasEnabled:), sel!(_setDeveloperExtrasEnabled:)]
        .into_iter()
        .find(|&sel| class.instance_method(sel).is_some())
        .is_some_and(|sel| takes_one_bool(class, sel))
}

/// Whether `class`'s instances have `sel` returning nothing and taking
/// exactly one BOOL (self, _cmd, the BOOL: three arguments, the third
/// encoded `B` on arm64 or `c` on x86_64), e.g. `v20@0:8B16`.
fn takes_one_bool(class: &AnyClass, sel: Sel) -> bool {
    class.instance_method(sel).is_some_and(|m| {
        m.arguments_count() == 3
            && m.return_type().to_bytes() == b"v"
            && m.argument_type(2).is_some_and(|t| matches!(t.to_bytes(), b"B" | b"c"))
    })
}

/// Turns on WebKit's developer extras (the context menu's Inspect
/// Element, and what `_WKInspector` needs to connect) for a web view
/// about to be made with `prefs`. Validated first; skipped (and logged
/// once) if this WebKit lacks it.
fn enable_developer_extras(prefs: &WKPreferences) {
    if !developer_extras_settable(prefs.class()) {
        log_devtools_missing("WKPreferences developerExtrasEnabled");
        return;
    }
    // SAFETY: KVC's setter for the key takes one BOOL (checked above),
    // and KVC unboxes the NSNumber for it.
    unsafe {
        prefs.setValue_forKey(
            Some(&NSNumber::new_bool(true)),
            &NSString::from_str(DEVELOPER_EXTRAS_KEY),
        );
    }
}

/// The first private piece of the inspector API this WebKit lacks, if
/// any. Asked of the classes, so no web view is needed.
fn devtools_missing() -> Option<&'static str> {
    if !developer_extras_settable(WKPreferences::class()) {
        return Some("WKPreferences developerExtrasEnabled");
    }
    if !WKWebView::class().responds_to(sel!(_inspector)) {
        return Some("-[WKWebView _inspector]");
    }
    if !has_method(WKWebView::class(), sel!(_inspector), Returns::Object) {
        return Some("-[WKWebView _inspector] returning an object");
    }
    let Some(inspector) = AnyClass::get(c"_WKInspector") else {
        return Some("_WKInspector");
    };
    [
        (sel!(show), Returns::Nothing, "-[_WKInspector show]"),
        (sel!(close), Returns::Nothing, "-[_WKInspector close]"),
        (sel!(isVisible), Returns::Bool, "-[_WKInspector isVisible]"),
    ]
    .into_iter()
    .find(|(sel, returns, _)| !has_method(inspector, *sel, *returns))
    .map(|(_, _, name)| name)
}

/// What a private no-argument method returns, as we send it.
#[derive(Clone, Copy)]
enum Returns {
    Nothing,
    Bool,
    Object,
}

/// Whether `class`'s instances have `sel` with the shape we send it: no
/// arguments (beyond self and _cmd), returning `returns`. Checked before
/// every private message, so a WebKit that changed one is skipped rather
/// than sent a message of the wrong type (which objc2 turns into a panic
/// in debug builds, and undefined behaviour otherwise).
fn has_method(class: &AnyClass, sel: Sel, returns: Returns) -> bool {
    class.instance_method(sel).is_some_and(|m| {
        let ret = m.return_type();
        let ok = match returns {
            Returns::Nothing => ret.to_bytes() == b"v",
            // BOOL is `B` on arm64 and `c` (signed char) on x86_64.
            Returns::Bool => matches!(ret.to_bytes(), b"B" | b"c"),
            Returns::Object => ret.to_bytes() == b"@",
        };
        ok && m.arguments_count() == 2
    })
}

/// Logs, once per process, that the developer tools are off for want of
/// `what`.
fn log_devtools_missing(what: &str) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        log::warn!("browser: no developer tools; this WebKit has no {what}");
    });
}

/// Whether this WebKit has the private inspector API the Developer tools
/// button needs (see the module docs); checked once. Without it the
/// button hides, and Safari's Develop menu (`isInspectable`) remains.
pub(crate) fn inspector_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| match devtools_missing() {
        Some(what) => {
            log_devtools_missing(what);
            false
        }
        None => true,
    })
}

/// Whether `object` answers `sel` with the shape we send it
/// ([`has_method`]): every private message below is sent only after
/// this says yes.
fn responds(object: &AnyObject, sel: Sel, returns: Returns) -> bool {
    has_method(object.class(), sel, returns)
}

/// Whether the user clicked a link ([`user_clicked`], from the page's
/// last real gesture), and whether the main frame started it. A nil
/// `sourceFrame` (an app-initiated load) is not the main frame.
fn origin_of(action: &WKNavigationAction, last_gesture: Option<Instant>) -> NavOrigin {
    let link_activated = unsafe { action.navigationType() } == WKNavigationType::LinkActivated;
    NavOrigin {
        user_initiated: user_clicked(link_activated, last_gesture, Instant::now()),
        from_main_frame: unsafe { action.sourceFrame() }.is_some_and(|f| unsafe { f.isMainFrame() }),
    }
}

/// [`Navigations`], holding the latest `WKNavigation` so no other object
/// can take its address while it is recorded.
#[derive(Default)]
struct NavState {
    numbers: Navigations,
    held: Option<Retained<WKNavigation>>,
}

impl NavState {
    /// The pane started a navigation (`nav`: what WebKit returned).
    fn begin(&mut self, nav: Option<Retained<WKNavigation>>) {
        self.numbers.begin(nav.as_deref().map(nav_id));
        self.held = nav;
    }

    /// WebKit started or committed a main-frame navigation.
    fn started(&mut self, nav: Option<&WKNavigation>) {
        if self.numbers.started(nav.map(nav_id)) {
            self.held = nav.map(|n| n.retain());
        }
    }
}

fn nav_id(nav: &WKNavigation) -> usize {
    ptr::from_ref(nav) as usize
}

fn url_string(url: Option<Retained<NSURL>>) -> String {
    url.and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

struct Ivars {
    /// Weak: the NativeWebView owns the events. WebKit may still hold the
    /// delegate for a moment after the view is dropped; nothing reaches
    /// the callbacks then.
    events: Weak<NativeEvents>,
    /// The page's last real gesture, stamped by the key monitor; shared
    /// with its `PageEntry`.
    gesture: Rc<Cell<Option<Instant>>>,
    /// The view's navigations (see [`NativeWebView::navigation`]).
    navigation: Rc<RefCell<NavState>>,
    /// [`user_started`] for the last main-frame navigation the policy
    /// let load: what a download response it fetches is judged by.
    main_user_started: Cell<bool>,
}

define_class!(
    // Navigation delegate, UI delegate and KVO observer in one object.
    // The web view holds it weakly (delegates) or not at all (KVO);
    // NativeWebView owns it, and it holds nothing back: no cycle.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HarnessWebViewDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    impl Delegate {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            key_path: Option<&NSString>,
            object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            context: *mut c_void,
        ) {
            // Only our own registrations exist on this private class, so
            // anything else is ignored rather than passed to NSObject
            // (whose default raises).
            if context != kvo_context() {
                return;
            }
            let (Some(key), Some(view)) =
                (key_path, object.and_then(|o| o.downcast_ref::<WKWebView>()))
            else {
                return;
            };
            // Read the current value rather than the change dictionary.
            match key.to_string().as_str() {
                "title" => {
                    let title = unsafe { view.title() }
                        .map(|t| t.to_string())
                        .unwrap_or_default();
                    self.post(move |e| (e.on_title)(title));
                }
                "URL" => {
                    // The address bar's. A same-document change is
                    // also a commit, which `did_same_document` reports.
                    let url = url_string(unsafe { view.URL() });
                    if !url.is_empty() {
                        self.post(move |e| (e.on_url)(url));
                    }
                }
                "loading" => {
                    let loading = unsafe { view.isLoading() };
                    self.post(move |e| (e.on_loading)(loading));
                }
                _ => {}
            }
        }
    }

    impl Delegate {
        /// `WKNavigationDelegatePrivate`'s same-document navigation:
        /// `pushState`, `replaceState`, back or forward between those,
        /// a `#fragment` (`kind`, `_WKSameDocumentNavigationType`, isn't
        /// needed). Observed on macOS 27 with the 27.2 SDK: it fires for
        /// a `pushState` made while the page still loads its images,
        /// which the old test (the URL changing with nothing loading)
        /// missed, and not for the URL falling back after a failed
        /// load, which that test counted as a visit. Private API (see the module docs): a WebKit that
        /// stopped calling it would leave same-document pages out of
        /// history, and nothing else.
        #[unsafe(method(_webView:navigation:didSameDocumentNavigation:))]
        fn did_same_document(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            _kind: isize,
        ) {
            // After the URL change it follows (KVO fires first), so the
            // pane already has the new URL when it hears of the commit.
            let url = url_string(unsafe { web_view.URL() });
            if !url.is_empty() {
                self.post(move |e| (e.on_commit)(url, true));
            }
        }
    }

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_action(
            &self,
            _web_view: &WKWebView,
            action: &WKNavigationAction,
            handler: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let url = url_string(unsafe { action.request() }.URL());
            // No target frame = a new-window request. Judge it like a
            // main-frame load: web URLs go on to createWebView (below).
            let to_main_frame =
                unsafe { action.targetFrame() }.is_none_or(|f| unsafe { f.isMainFrame() });
            let origin = origin_of(action, self.ivars().gesture.get());
            // `<a download>` and the like. macOS 11.3+; we require 12.
            let decision = if unsafe { action.shouldPerformDownload() } {
                decide_download(&url, origin)
            } else {
                decide_navigation(&url, to_main_frame, origin)
            };
            // A main-frame load (not a new window, which becomes a tab
            // of its own): remember who started it for its response.
            if decision == NavDecision::Load
                && unsafe { action.targetFrame() }.is_some_and(|f| unsafe { f.isMainFrame() })
            {
                // The app's own loads are told apart by the view's
                // record at response time, not here (WebKit reports
                // them from the main frame too).
                let source = match unsafe { action.sourceFrame() } {
                    Some(f) if !unsafe { f.isMainFrame() } => SourceFrame::Sub,
                    _ => SourceFrame::Main,
                };
                self.ivars().main_user_started.set(user_started(
                    source,
                    self.ivars().gesture.get(),
                    Instant::now(),
                ));
            }
            let policy = match decision {
                NavDecision::Load => WKNavigationActionPolicy::Allow,
                _ => WKNavigationActionPolicy::Cancel,
            };
            handler.call((policy,));
            self.act_on(decision, &url);
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response(
            &self,
            _web_view: &WKWebView,
            navigation: &WKNavigationResponse,
            handler: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let response = unsafe { navigation.response() };
            let disposition = response
                .downcast_ref::<NSHTTPURLResponse>()
                .and_then(|r| r.valueForHTTPHeaderField(ns_string!("Content-Disposition")))
                .map(|d| d.to_string());
            if is_download(unsafe { navigation.canShowMIMEType() }, disposition.as_deref()) {
                // Never WKNavigationResponsePolicy::Download: the default
                // browser does downloads, so no download delegate here.
                handler.call((WKNavigationResponsePolicy::Cancel,));
                let url = url_string(response.URL());
                // A response carries no navigation type: judge it by the
                // main-frame navigation that fetched it, the latest
                // (WebKit started it before asking): the app's, or one
                // the user started on the page.
                let started = self.ivars().navigation.borrow().numbers.began()
                    || self.ivars().main_user_started.get();
                let origin = response_origin(unsafe { navigation.isForMainFrame() }, started);
                self.act_on(decide_download(&url, origin), &url);
            } else {
                handler.call((WKNavigationResponsePolicy::Allow,));
            }
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, _web_view: &WKWebView, navigation: Option<&WKNavigation>) {
            // Page-initiated navigations too: the pane's own count
            // never sees those.
            self.ivars().navigation.borrow_mut().started(navigation);
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, web_view: &WKWebView, navigation: Option<&WKNavigation>) {
            // Normally the one that started; a nil here says nothing.
            if navigation.is_some() {
                self.ivars().navigation.borrow_mut().started(navigation);
            }
            let url = url_string(unsafe { web_view.URL() });
            if !url.is_empty() {
                self.post(move |e| (e.on_commit)(url, false));
            }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(
            &self,
            _web_view: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.failed(navigation, error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(
            &self,
            _web_view: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.failed(navigation, error);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn content_process_terminated(&self, _web_view: &WKWebView) {
            let navigation = self.ivars().navigation.borrow().numbers.current();
            self.post(move |e| {
                (e.on_failed)(None, "The page stopped unexpectedly.".to_string(), navigation)
            });
        }
    }

    unsafe impl WKUIDelegate for Delegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _web_view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            let url = url_string(unsafe { action.request() }.URL());
            match decide_new_window(&url, origin_of(action, self.ivars().gesture.get())) {
                // Inline (see `on_new_window`): a tab switch right after
                // the click drops this view, and a post would be skipped.
                NavDecision::Load => {
                    if let Some(events) = self.ivars().events.upgrade() {
                        (events.on_new_window)(url);
                    }
                }
                other => self.act_on(other, &url),
            }
            // We never hand WebKit a second view; the app opens a tab.
            None
        }
    }
);

impl Delegate {
    fn new(
        events: Weak<NativeEvents>,
        gesture: Rc<Cell<Option<Instant>>>,
        navigation: Rc<RefCell<NavState>>,
        mtm: MainThreadMarker,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            events,
            gesture,
            navigation,
            main_user_started: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }

    /// Queues `f` on the main dispatch queue (see [`post_event`]).
    fn post(&self, f: impl FnOnce(&NativeEvents) + 'static) {
        post_event(self.ivars().events.clone(), self.mtm(), f);
    }

    /// Carries out a cancel-side decision (the policy handler has
    /// already been called).
    fn act_on(&self, decision: NavDecision, url: &str) {
        match decision {
            NavDecision::External => {
                if let Some(events) = self.ivars().events.upgrade() {
                    (events.open_external)(url);
                }
            }
            NavDecision::Unsupported => {
                self.post(|e| (e.on_notice)(DOWNLOAD_UNSUPPORTED.to_string()));
            }
            NavDecision::Load | NavDecision::Ignore => {}
        }
    }

    /// A load failure of `navigation`, reported only while that is the
    /// view's latest navigation ([`Navigations::failure`]).
    fn failed(&self, navigation: Option<&WKNavigation>, error: &NSError) {
        if is_benign_failure(&error.domain().to_string(), error.code()) {
            return;
        }
        // Its own number, not the latest's: by the time the post runs,
        // the pane or the page may have started another navigation.
        let tag = self.ivars().navigation.borrow().numbers.failure(navigation.map(nav_id));
        let Some(navigation) = tag else {
            log::debug!("browser: dropping a load failure of an earlier navigation");
            return;
        };
        let message = error.localizedDescription().to_string();
        // NSURLErrorFailingURLStringErrorKey's value. WebKit sets it on
        // its load errors; without it the pane falls back to what it
        // asked for last.
        let url = error
            .userInfo()
            .objectForKey(ns_string!("NSErrorFailingURLStringKey"))
            .and_then(|v| v.downcast::<NSString>().ok())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        self.post(move |e| (e.on_failed)(url, message, navigation));
    }
}

/// Queues `f` on the main dispatch queue (see [`NativeEvents`]). It is
/// skipped if the NativeWebView is gone by then.
fn post_event(
    events: Weak<NativeEvents>,
    mtm: MainThreadMarker,
    f: impl FnOnce(&NativeEvents) + 'static,
) {
    let job = MainThreadBound::new((events, f), mtm);
    DispatchQueue::main().exec_async(move || {
        // The main queue only ever runs on the main thread.
        let mtm = MainThreadMarker::new().expect("main queue off the main thread");
        let (events, f) = job.into_inner(mtm);
        if let Some(events) = events.upgrade() {
            f(&events);
        }
    });
}

/// A live page, as the monitor looks it up from its view.
struct PageEntry {
    /// The `WKWebView`'s address; the entry goes when the view does.
    view: usize,
    /// gpui's focus is on this page's side of its tab: in the tab, not
    /// its address bar (see [`route_key`]).
    pane_focused: Rc<Cell<bool>>,
    /// The page's last real gesture (see the module docs).
    gesture: Rc<Cell<Option<Instant>>>,
    events: Weak<NativeEvents>,
    /// The view holding the page, which carries its punch-through mask.
    container: Retained<PageContainer>,
}

thread_local! {
    static PAGES: RefCell<Vec<PageEntry>> = const { RefCell::new(Vec::new()) };
    /// Each window's punch-through holes and sprite
    /// ([`set_punch_through`]), by the address of its gpui view. A
    /// window with none has no entry.
    static HOLES: RefCell<Vec<(usize, Punch)>> = const { RefCell::new(Vec::new()) };
    /// The conductor's mask images, one per sprite frame shown over a
    /// page ([`mask_image`]).
    static MASK_IMAGES: RefCell<Vec<MaskImage>> = const { RefCell::new(Vec::new()) };
    static KEY_MONITOR: Cell<bool> = const { Cell::new(false) };
    /// The ⌘-chords lately handed to a page, newest last, retained so a
    /// pointer can't be reused by another event. WebKit sends back the
    /// ones the page leaves alone as these same objects.
    static FORWARDED: RefCell<VecDeque<Retained<NSEvent>>> =
        const { RefCell::new(VecDeque::new()) };
}

/// More than a page could have in flight at once (one per keypress,
/// each settled within a web-process round trip).
const FORWARDED_CAP: usize = 8;

/// Installs the key monitor (see the docs in `webview.rs`) once per process.
fn install_key_monitor() {
    if KEY_MONITOR.replace(true) {
        return;
    }
    let handler = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit hands the handler a live event for the call.
        let ev = unsafe { event.as_ref() };
        if ev.r#type() == NSEventType::LeftMouseDown {
            note_page_click(ev);
            return event.as_ptr();
        }
        if ev.r#type() == NSEventType::LeftMouseUp {
            // A link activates on mouse-up; a press held a while still
            // counts.
            if let Some(entry) = page_hit(ev) {
                entry.gesture.set(Some(Instant::now()));
            }
            return event.as_ptr();
        }
        note_page_key_gesture(ev);
        if route_page_key(ev) {
            ptr::null_mut()
        } else {
            event.as_ptr()
        }
    });
    let mask = NSEventMask::KeyDown | NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp;
    // SAFETY: the block has the handler signature AppKit documents.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) };
    match monitor {
        // Never removed: one monitor serves every web view in every
        // window, for the life of the app.
        Some(monitor) => std::mem::forget(monitor),
        None => {
            log::warn!("browser: no key monitor; ⌘-keys over a page go to the app");
            KEY_MONITOR.set(false);
        }
    }
}

/// The monitor's call for one keyDown: `true` consumes it.
fn route_page_key(event: &NSEvent) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    if take_forwarded(event) {
        // The page's script left it alone. An editing key becomes its
        // action on the page, never gpui's (its global ⌘C would copy
        // diff lines). Anything else is offered to the menu, and if the
        // menu doesn't take it either, AppKit finishes it as usual (⌘`
        // cycles windows after key equivalents fail).
        let app = NSApplication::sharedApplication(mtm);
        if let Some(edit) = event_chords_of(event).first().and_then(page_edit) {
            // SAFETY: a standard responder action, sent with no sender
            // to the key window's first responder (the page). Nobody
            // taking it lets AppKit go on rather than swallowing the key.
            return unsafe { app.sendAction_to_from(edit_action(edit), None, None) };
        }
        return app.mainMenu().is_some_and(|menu| menu.performKeyEquivalent(event));
    }
    let command = event.modifierFlags().contains(NSEventModifierFlags::Command);
    if !command {
        return false;
    }
    // A page of ours, or an inspector docked beside one: either takes
    // the chord the same way (gpui's view would otherwise get ⌘C/⌘V
    // before it).
    let Some(held) = event.window(mtm).as_deref().and_then(focused_view) else {
        return false;
    };
    let pane_focused = held.entry().is_some_and(|e| e.pane_focused.get());
    let page = held.web_view();
    let for_app = APP_CHORDS.with(|app| {
        let app = app.borrow();
        event_chords_of(event).iter().any(|c| is_app_shortcut(c, &app))
    });
    if route_key(true, pane_focused, command, for_app) != KeyRoute::Page {
        return false;
    }
    FORWARDED.with(|f| {
        let mut f = f.borrow_mut();
        if f.len() == FORWARDED_CAP {
            f.pop_front();
        }
        f.push_back(event.retain());
    });
    // WebKit takes it only as the window's first responder; otherwise
    // it goes on as before.
    let taken = page.performKeyEquivalent(event);
    if !taken {
        take_forwarded(event);
    }
    taken
}

/// Whether `event` is one we handed to a page, forgetting it if so.
fn take_forwarded(event: &NSEvent) -> bool {
    FORWARDED.with(|f| {
        let mut f = f.borrow_mut();
        match f.iter().position(|e| ptr::eq(&**e, event)) {
            Some(i) => {
                f.remove(i);
                true
            }
            None => false,
        }
    })
}

/// [`event_chords`] for a key event.
fn event_chords_of(event: &NSEvent) -> Vec<Chord> {
    let flags = event.modifierFlags();
    let typed = |mods: NSEventModifierFlags| {
        event
            .charactersByApplyingModifiers(mods)
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    event_chords(
        &typed(NSEventModifierFlags::Command),
        &typed(NSEventModifierFlags::Command | NSEventModifierFlags::Shift),
        event.keyCode(),
        flags.contains(NSEventModifierFlags::Command),
        flags.contains(NSEventModifierFlags::Shift),
        flags.contains(NSEventModifierFlags::Option),
        flags.contains(NSEventModifierFlags::Control),
    )
}

fn edit_action(edit: PageEdit) -> Sel {
    match edit {
        PageEdit::Copy => sel!(copy:),
        PageEdit::Paste => sel!(paste:),
        PageEdit::Cut => sel!(cut:),
        PageEdit::SelectAll => sel!(selectAll:),
        PageEdit::Undo => sel!(undo:),
        PageEdit::Redo => sel!(redo:),
    }
}

/// A view of ours the key monitor acts for ([`monitor_target`]).
enum Held {
    /// One of our pages.
    Page(Retained<WKWebView>),
    /// An inspector docked beside a page, in that page's container
    /// (by address).
    Inspector { view: Retained<WKWebView>, container: usize },
}

impl Held {
    /// The web view that takes a forwarded chord.
    fn web_view(&self) -> &WKWebView {
        match self {
            Held::Page(view) | Held::Inspector { view, .. } => view,
        }
    }

    /// The page entry this belongs to: the page's own, or that of the
    /// page whose container holds the inspector.
    fn entry(&self) -> Option<PageHit> {
        match self {
            Held::Page(page) => page_entry(page),
            Held::Inspector { container, .. } => PAGES.with(|pages| {
                pages
                    .borrow()
                    .iter()
                    .find(|p| Retained::as_ptr(&p.container) as usize == *container)
                    .map(PageHit::of)
            }),
        }
    }
}

/// The view of ours holding `window`'s keyboard focus (itself or a view
/// inside it), if any: a page, or an inspector docked beside one.
fn focused_view(window: &NSWindow) -> Option<Held> {
    held_by(window.firstResponder()?.downcast::<NSView>().ok()?)
}

/// The page of ours holding `window`'s keyboard focus, if any. An
/// inspector holding it is not the page (no gesture is stamped for it).
fn focused_page(window: &NSWindow) -> Option<Retained<WKWebView>> {
    match focused_view(window)? {
        Held::Page(page) => Some(page),
        Held::Inspector { .. } => None,
    }
}

/// The view of ours that is `view` or holds it ([`monitor_target`]).
fn held_by(view: Retained<NSView>) -> Option<Held> {
    let mut chain = vec![view];
    while let Some(up) = chain.last().and_then(|v| unsafe { v.superview() }) {
        chain.push(up);
    }
    let addrs: Vec<usize> = chain.iter().map(|v| Retained::as_ptr(v) as usize).collect();
    let web_views: Vec<bool> = chain.iter().map(|v| v.isKindOfClass(WKWebView::class())).collect();
    let (pages, containers): (Vec<usize>, Vec<usize>) = PAGES.with(|p| {
        p.borrow()
            .iter()
            .map(|e| (e.view, Retained::as_ptr(&e.container) as usize))
            .unzip()
    });
    match monitor_target(&addrs, &web_views, &pages, &containers)? {
        MonitorTarget::Page(at) => chain.swap_remove(at).downcast::<WKWebView>().ok().map(Held::Page),
        MonitorTarget::Inspector(at) => {
            let container = addrs.iter().copied().find(|a| containers.contains(a))?;
            let view = chain.swap_remove(at).downcast::<WKWebView>().ok()?;
            Some(Held::Inspector { view, container })
        }
    }
}

/// What the monitor needs of the page a mouse event lands on, if it
/// lands on one of ours. Hidden pages aren't hit.
struct PageHit {
    pane_focused: Rc<Cell<bool>>,
    gesture: Rc<Cell<Option<Instant>>>,
    events: Weak<NativeEvents>,
}

impl PageHit {
    fn of(p: &PageEntry) -> Self {
        PageHit {
            pane_focused: p.pane_focused.clone(),
            gesture: p.gesture.clone(),
            events: p.events.clone(),
        }
    }
}

/// The view of ours a mouse event lands on, if any ([`held_by`]),
/// through the containers' own hit test (so never inside a hole).
fn mouse_hit(event: &NSEvent) -> Option<Held> {
    let mtm = MainThreadMarker::new()?;
    event
        .window(mtm)
        .and_then(|w| w.contentView())
        .and_then(|content| content.hitTest(event.locationInWindow()))
        .and_then(held_by)
}

/// The page of ours a mouse event lands on. An inspector docked beside
/// it is not the page: a click there is never a page gesture.
fn page_hit(event: &NSEvent) -> Option<PageHit> {
    match mouse_hit(event)? {
        Held::Page(page) => page_entry(&page),
        Held::Inspector { .. } => None,
    }
}

fn page_entry(page: &WKWebView) -> Option<PageHit> {
    let addr = page as *const WKWebView as usize;
    PAGES.with(|pages| pages.borrow().iter().find(|p| p.view == addr).map(PageHit::of))
}

/// A left mouse-down: when it lands on one of our pages, that page's tab
/// takes gpui's focus (the click itself goes on to the page), and the
/// page's last gesture is now. One in an inspector docked beside a page
/// moves gpui's focus to that tab too, so its ⌘-chords reach it and
/// leaving the tab takes its keyboard back, but stamps no gesture.
fn note_page_click(event: &NSEvent) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(held) = mouse_hit(event) else {
        return;
    };
    let is_page = matches!(held, Held::Page(_));
    let Some(entry) = held.entry() else {
        return;
    };
    if is_page {
        entry.gesture.set(Some(Instant::now()));
    }
    // Now, not when gpui's focus lands: a ⌘V right after the click must
    // already go to the page.
    entry.pane_focused.set(true);
    post_event(entry.events, mtm, |e| (e.on_click)());
}

/// Return, keypad Enter or Space while a page has the keyboard: the keys
/// that activate a focused link or button, so the page's last gesture is
/// now.
fn note_page_key_gesture(event: &NSEvent) {
    const RETURN: u16 = 36;
    const SPACE: u16 = 49;
    const KEYPAD_ENTER: u16 = 76;
    if !matches!(event.keyCode(), RETURN | SPACE | KEYPAD_ENTER) {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if let Some(entry) = event
        .window(mtm)
        .as_deref()
        .and_then(focused_page)
        .and_then(|page| page_entry(&page))
    {
        entry.gesture.set(Some(Instant::now()));
    }
}

/// The page container's state.
struct ContainerIvars {
    /// Where `set_frame` last put the page, in gpui window coordinates
    /// (x, y, width, height); `None` before its first frame.
    page: Cell<Option<(f32, f32, f32, f32)>>,
    /// The mask in place, page-local; `hitTest:` reads it too
    /// ([`PageMask::hit`]), so clicks fall through where the page is
    /// cut away and anywhere in the conductor's rect, his transparent
    /// pixels included. `None`: no mask.
    mask: RefCell<Option<PageMask>>,
    /// The mask's sublayer showing the sprite's mask image, made on
    /// first use; in the mask only while it shows an image.
    sprite_layer: RefCell<Option<Retained<CALayer>>>,
}

define_class!(
    // The page's container (see the module docs): a plain layer-backed
    // view whose only subview is the WKWebView, so the mask and the hit
    // test are ours and WebKit's own layers stay untouched. Flipped, so
    // its coordinates are the page-local top-left ones the holes use.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HarnessPageContainer"]
    #[ivars = ContainerIvars]
    struct PageContainer;

    impl PageContainer {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// Nothing here inside a hole, so AppKit goes on to gpui's view
        /// under it: the conductor gets the click or drag. The key
        /// monitor's `page_hit` asks this same hit test, so it never
        /// counts such a click as the page's.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            // `point` is in the superview's coordinates.
            let parent = unsafe { self.superview() };
            let local = self.convertPoint_fromView(point, parent.as_deref());
            let in_hole = self
                .ivars()
                .mask
                .borrow()
                .as_ref()
                .is_some_and(|m| m.hit(local.x as f32, local.y as f32));
            if in_hole {
                None
            } else {
                unsafe { msg_send![super(self), hitTest: point] }
            }
        }
    }
);

impl PageContainer {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ContainerIvars {
            page: Cell::new(None),
            mask: RefCell::new(None),
            sprite_layer: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        this.setWantsLayer(true);
        this
    }

    /// Recuts the mask from the window's holes and sprite and where the
    /// page now is, if that changed its shape ([`mask_changed`]), or
    /// just swaps the sprite's image if only his frame changed
    /// ([`mask_frame_changed`]); otherwise the layer isn't touched.
    fn refresh_mask(&self) {
        let Some(page) = self.ivars().page.get() else {
            return;
        };
        let Some(parent) = (unsafe { self.superview() }) else {
            return;
        };
        let punch = window_punch(Retained::as_ptr(&parent) as usize);
        let sprite = punch.sprite.as_ref().and_then(|s| sprite_in_page(s.mask(), page));
        // His image layer's rect, overhang included: a tooltip's hole
        // keeps clear of it as of his other holes.
        let figure = punch.sprite.as_ref().map(|s| {
            let frame = frame_size(&s.image);
            sprite_layer_rect(s.rect, frame.0, frame.1)
        });
        let holes = punch.holes.combined(figure);
        let next = page_mask(holes_in_page(&holes, page), sprite, page.2, page.3);
        let (reshape, new_frame) = {
            let applied = self.ivars().mask.borrow();
            (
                mask_changed(applied.as_ref(), next.as_ref()),
                mask_frame_changed(applied.as_ref(), next.as_ref()),
            )
        };
        if !reshape && !new_frame {
            return;
        }
        // His picture, while he is over this page.
        let image = sprite.and(punch.sprite.as_ref()).map(|s| &s.image);
        let applied = if reshape || !self.showing_sprite() {
            self.apply_mask(next.as_ref(), image)
        } else {
            self.show_frame(image);
            true
        };
        if applied {
            *self.ivars().mask.borrow_mut() = next;
        }
    }

    /// Sets (or, for `None`, removes) the layer mask: the container's
    /// bounds with the holes and the sprite's rect cut out by the
    /// even-odd rule, and the sprite's mask image filling his rect back
    /// in where he is transparent. A sublayer can only add to the
    /// mask's alpha (it composites over the shape), so his rect must be
    /// a hole in the shape for the image to cut anything; without an
    /// image (it couldn't be made) the whole rect stays cut, as before
    /// his outline was followed. Holes never overlap each other (the
    /// conductor's bubble and badge sit 2pt beside him, beyond the
    /// image's 1pt overhang, and a tooltip's hole is cut clear of all
    /// three: [`HoleSources::combined`]); two that did would cancel
    /// where they meet. With implicit animations off, so the cut follows him
    /// instead of easing after him. `false` when there is no layer yet:
    /// nothing was applied.
    fn apply_mask(&self, mask: Option<&PageMask>, image: Option<&Arc<RenderImage>>) -> bool {
        let Some(layer) = self.layer() else {
            return false;
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        match mask {
            None => {
                unsafe { layer.setMask(None) };
                self.hide_sprite();
            }
            Some(mask) => {
                // AppKit's conversion to the layer's own coordinates,
                // rather than a guess at whether it is flipped.
                let outer = self.convertRectToLayer(self.bounds());
                let in_mask = |hole: Hole| {
                    let r = self.convertRectToLayer(NSRect::new(
                        NSPoint::new(hole.x as f64, hole.y as f64),
                        NSSize::new(hole.w as f64, hole.h as f64),
                    ));
                    NSRect::new(
                        NSPoint::new(r.origin.x - outer.origin.x, r.origin.y - outer.origin.y),
                        r.size,
                    )
                };
                let path = CGMutablePath::new();
                let bounds = NSRect::new(NSPoint::new(0.0, 0.0), outer.size);
                unsafe { CGMutablePath::add_rect(Some(&path), ptr::null(), bounds) };
                for hole in mask.holes.iter().copied().chain(mask.sprite.map(|s| s.rect)) {
                    let rect = in_mask(hole);
                    // `holes_in_page` clamped the radius to what
                    // CoreGraphics accepts.
                    let r = hole.radius as f64;
                    unsafe {
                        if r > 0.0 {
                            CGMutablePath::add_rounded_rect(Some(&path), ptr::null(), rect, r, r);
                        } else {
                            CGMutablePath::add_rect(Some(&path), ptr::null(), rect);
                        }
                    }
                }
                let shape = layer
                    .mask()
                    .and_then(|m| m.downcast::<CAShapeLayer>().ok())
                    .unwrap_or_else(CAShapeLayer::new);
                shape.setFrame(outer);
                shape.setFillRule(unsafe { kCAFillRuleEvenOdd });
                shape.setPath(Some(&path));
                if let Some(window) = self.window() {
                    shape.setContentsScale(window.backingScaleFactor());
                }
                match (mask.sprite, image) {
                    (Some(sprite), Some(image)) => {
                        let frame = frame_size(image);
                        let at = sprite_layer_rect(sprite.rect, frame.0, frame.1);
                        self.show_sprite(&shape, in_mask(at), frame, image);
                    }
                    _ => self.hide_sprite(),
                }
                unsafe { layer.setMask(Some(&shape)) };
            }
        }
        CATransaction::commit();
        true
    }

    /// Whether the sprite's image layer is in the mask now.
    fn showing_sprite(&self) -> bool {
        self.ivars().sprite_layer.borrow().as_ref().is_some_and(|l| l.superlayer().is_some())
    }

    /// Puts the sprite's image layer in `shape` at `rect` (the mask's
    /// own coordinates) showing `image`'s mask image, or takes it out
    /// if that image can't be made (his rect is then cut whole).
    fn show_sprite(
        &self,
        shape: &CAShapeLayer,
        rect: NSRect,
        frame: (usize, usize),
        image: &Arc<RenderImage>,
    ) {
        let Some(mask_image) = mask_image(image) else {
            self.hide_sprite();
            return;
        };
        let sub = self.ivars().sprite_layer.borrow_mut().get_or_insert_with(CALayer::new).clone();
        sub.setFrame(rect);
        // The padded image stretched over the padded rect, which
        // `sprite_layer_rect` sized so it lands pixel for pixel on the
        // sprite gpui draws; its scale is its pixels per point (2 for
        // his 176px frame in 88pt). Image contents draw upright in a
        // geometry-flipped layer tree (an offscreen CARenderer probe of
        // this mask, flipped and not), so the rows need no flip.
        sub.setContentsGravity(unsafe { kCAGravityResize });
        if rect.size.width > 0.0 {
            sub.setContentsScale((frame.0 + 2 * SPRITE_PAD_PX) as f64 / rect.size.width);
        }
        set_contents(&sub, &mask_image);
        if sub.superlayer().is_none_or(|l| !std::ptr::eq(&*l, &**shape)) {
            shape.addSublayer(&sub);
        }
    }

    /// Swaps the sprite's image for `image`'s, where he stands: his
    /// next animation frame. In a transaction with actions off, as a
    /// plain layer's `contents` would otherwise cross-fade.
    fn show_frame(&self, image: Option<&Arc<RenderImage>>) {
        let Some(sub) = self.ivars().sprite_layer.borrow().clone() else {
            return;
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        match image.and_then(mask_image) {
            Some(mask_image) => set_contents(&sub, &mask_image),
            // No image for this frame: cut his whole rect.
            None => sub.removeFromSuperlayer(),
        }
        CATransaction::commit();
    }

    /// Takes the sprite's image layer out of the mask, if it's there.
    fn hide_sprite(&self) {
        if let Some(sub) = self.ivars().sprite_layer.borrow().as_ref() {
            sub.removeFromSuperlayer();
        }
    }
}

/// What one window cuts out of its pages: the conductor's bubble or
/// badge and a toolbar tooltip, whole, by source, and his sprite, by
/// its outline ([`set_punch_through`], [`set_tooltip_hole`]).
#[derive(Clone, Default, PartialEq)]
struct Punch {
    holes: HoleSources,
    sprite: Option<Sprite>,
}

/// A sprite frame's mask image ([`inverted_alpha`] as a `CGImage`),
/// made the first time that frame shows over a page and kept while
/// the frame lives.
struct MaskImage {
    /// The frame's `ImageId`, never reused.
    id: usize,
    /// The frame itself, to drop the entry once it's gone (his frames
    /// are re-rendered, with new ids, when the accent changes).
    frame: ArcWeak<RenderImage>,
    image: CFRetained<CGImage>,
}

/// The mask image for `frame`, from the cache or made now (once per
/// frame: after the first pass through his animation, a frame change
/// costs a lookup). `None` if it can't be made; that is logged once.
fn mask_image(frame: &Arc<RenderImage>) -> Option<CFRetained<CGImage>> {
    MASK_IMAGES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(hit) = cache.iter().find(|m| m.id == frame.id.0) {
            return Some(hit.image.clone());
        }
        cache.retain(|m| m.frame.strong_count() > 0);
        let Some(image) = make_mask_image(frame) else {
            thread_local!(static LOGGED: Cell<bool> = const { Cell::new(false) });
            if !LOGGED.replace(true) {
                log::warn!("browser: couldn't make the conductor's mask image; cutting his whole rect");
            }
            return None;
        };
        cache.push(MaskImage { id: frame.id.0, frame: Arc::downgrade(frame), image: image.clone() });
        Some(image)
    })
}

/// A conductor frame's pixel size (his `RenderImage`s hold one frame).
fn frame_size(frame: &RenderImage) -> (usize, usize) {
    let size = frame.size(0);
    (
        usize::try_from(size.width.0).unwrap_or(0),
        usize::try_from(size.height.0).unwrap_or(0),
    )
}

/// `frame`'s inverted, padded alpha ([`inverted_alpha`]) as an 8-bit
/// gray + alpha premultiplied `CGImage`, top row first. The bytes are
/// copied into a `CFData` the image owns.
fn make_mask_image(frame: &RenderImage) -> Option<CFRetained<CGImage>> {
    let (w, h) = frame_size(frame);
    let bytes = inverted_alpha(frame.as_bytes(0)?, w, h)?;
    let (w, h) = (w + 2 * SPRITE_PAD_PX, h + 2 * SPRITE_PAD_PX);
    let data = CFData::from_bytes(&bytes);
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    let gray = CGColorSpace::new_device_gray()?;
    // SAFETY: the provider holds w × h × 2 bytes, as described; a
    // null decode array is allowed.
    unsafe {
        CGImage::new(
            w,
            h,
            8,
            16,
            w * 2,
            Some(&gray),
            CGBitmapInfo(CGImageAlphaInfo::PremultipliedLast.0),
            Some(&provider),
            ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

/// Shows `image` as `layer`'s contents.
fn set_contents(layer: &CALayer, image: &CGImage) {
    let image: &CFType = image;
    // SAFETY: a CGImage is a valid layer `contents` object.
    unsafe { layer.setContents(Some(image.as_ref())) };
}

/// What [`set_punch_through`] last gave for the window whose gpui view
/// is at `parent`.
fn window_punch(parent: usize) -> Punch {
    HOLES.with(|h| {
        h.borrow()
            .iter()
            .find(|(view, _)| *view == parent)
            .map(|(_, punch)| punch.clone())
            .unwrap_or_default()
    })
}

/// The gpui view of `window`, which the pages are added to.
fn gpui_view(window: &Window) -> Option<Retained<NSView>> {
    // Window has an inherent `window_handle()` (gpui's own handle
    // type); this is the raw-window-handle one.
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    // SAFETY: gpui hands out its live GPUIView, an NSView subclass,
    // valid while `window` is borrowed. We retain it for the call.
    unsafe { Retained::retain(appkit.ns_view.as_ptr().cast::<NSView>()) }
}

/// Where gpui draws something that must show through, and take the
/// pointer, over any page in `window`: `holes`, cut whole (the
/// conductor's bubble or badge), and `sprite`, his figure, cut where
/// its picture is opaque, in window coordinates (see [`Hole`]). Called
/// every frame (empty and `None` for nothing); the same as last time
/// costs a comparison. A change recuts each of the window's pages (a
/// new frame alone swaps their mask image), and `set_frame` recuts a
/// page that moved. A tooltip's hole ([`set_tooltip_hole`]) is its own
/// and stays.
pub(crate) fn set_punch_through(window: &Window, holes: Vec<Hole>, sprite: Option<Sprite>) {
    // Where gpui will actually draw him: on the device-pixel grid.
    let scale = window.scale_factor();
    let sprite = sprite.map(|s| Sprite { rect: snap_to_device(s.rect, scale), ..s });
    update_punch(window, |punch| {
        let holes_changed = punch.holes.set(HoleSource::Conductor, holes);
        let sprite_changed = punch.sprite != sprite;
        punch.sprite = sprite;
        holes_changed || sprite_changed
    });
}

/// Where a browser toolbar's tooltip is drawn over `window` this frame
/// (`None`: no tooltip), cut whole from its pages as the conductor's
/// bubble is. The browser pane reports it every frame it draws its page
/// (`mod.rs`), so one that hid is cleared the frame it goes. The same
/// as last time costs a comparison.
pub(crate) fn set_tooltip_hole(window: &Window, hole: Option<Hole>) {
    update_punch(window, |punch| {
        punch.holes.set(HoleSource::Tooltip, hole.into_iter().collect())
    });
}

/// Applies `change` to `window`'s punch-through (`true`: it changed
/// something), and on a change recuts each of the window's pages. A
/// window left with nothing to cut has no entry.
fn update_punch(window: &Window, change: impl FnOnce(&mut Punch) -> bool) {
    let Some(parent) = gpui_view(window) else {
        return;
    };
    let parent = Retained::as_ptr(&parent) as usize;
    let changed = HOLES.with(|h| {
        let mut h = h.borrow_mut();
        let at = h.iter().position(|(view, _)| *view == parent);
        let mut punch = at.map(|i| h[i].1.clone()).unwrap_or_default();
        if !change(&mut punch) {
            return false;
        }
        let empty = punch.holes.is_empty() && punch.sprite.is_none();
        match (at, empty) {
            (Some(i), true) => {
                h.remove(i);
            }
            (Some(i), false) => h[i].1 = punch,
            (None, true) => {}
            (None, false) => h.push((parent, punch)),
        }
        true
    });
    if !changed {
        return;
    }
    let containers: Vec<Retained<PageContainer>> =
        PAGES.with(|pages| pages.borrow().iter().map(|p| p.container.clone()).collect());
    for container in containers {
        if unsafe { container.superview() }
            .is_some_and(|v| Retained::as_ptr(&v) as usize == parent)
        {
            container.refresh_mask();
        }
    }
}

/// A `WKWebView` living on top of the gpui window's view. Main thread
/// only (it is neither `Send` nor `Sync`).
pub(crate) struct NativeWebView {
    view: Retained<WKWebView>,
    /// The view holding `view`, the one added to gpui's view: it is
    /// what is framed, shown and hidden, and it carries the mask.
    container: Retained<PageContainer>,
    /// `view`'s superview, filling `container`: a plain, unflipped
    /// NSView, where WebKit docks the inspector beside the page (see
    /// the module docs).
    dock: Retained<NSView>,
    /// Owned here: the web view only holds its delegates weakly.
    delegate: Retained<Delegate>,
    _events: Rc<NativeEvents>,
    /// gpui's focus is on this page's side of its tab (not its address
    /// bar); shared with the monitor through `PAGES`.
    pane_focused: Rc<Cell<bool>>,
    /// Which navigation is the latest ([`Navigations`]); shared with
    /// the delegate, which tags failures with it.
    navigation: Rc<RefCell<NavState>>,
}

impl NativeWebView {
    /// Adds a hidden web view to `window`'s view and starts loading `url`
    /// (nothing, for an empty `url`). Call `set_frame` and
    /// `set_visible(true)` to show it.
    pub(crate) fn new(window: &Window, url: &str, events: NativeEvents) -> anyhow::Result<Self> {
        let mtm = MainThreadMarker::new().context("web view created off the main thread")?;
        install_key_monitor();
        // Window has an inherent `window_handle()` (gpui's own handle
        // type); this is the raw-window-handle one.
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|e| anyhow!("window has no native handle: {e}"))?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            bail!("window is not an AppKit window");
        };
        // SAFETY: gpui hands out its live GPUIView, an NSView subclass,
        // valid while `window` is borrowed. We retain it for the call.
        let parent = unsafe { Retained::retain(appkit.ns_view.as_ptr().cast::<NSView>()) }
            .context("window handle has no view")?;

        let view = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            // One persistent store for every tab: cookies and storage
            // survive restarts and are shared across browser tabs.
            config.setWebsiteDataStore(&WKWebsiteDataStore::defaultDataStore(mtm));
            // Sites serve their full page only to an agent that names
            // Safari; WebKit appends this to its own agent.
            config.setApplicationNameForUserAgent(Some(&NSString::from_str(
                user_agent_app_name(),
            )));
            // macOS defaults this to YES: any script could open windows
            // (each a new tab here) with no click. NO (iOS's default)
            // keeps `window.open` to a user gesture.
            config
                .preferences()
                .setJavaScriptCanOpenWindowsAutomatically(false);
            // Right-click → Inspect Element, and the Developer tools
            // button's inspector (private; see the module docs).
            enable_developer_extras(&config.preferences());
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), NSRect::ZERO, &config)
        };
        // Safari's Web Inspector; macOS 13.3+ (we support 12).
        if view.respondsToSelector(sel!(setInspectable:)) {
            unsafe { view.setInspectable(true) };
        }
        // The page fills its dock view, which fills the container,
        // which is what moves. With an inspector docked, WebKit splits
        // the dock view between them and these masks (and WebKit's own
        // on the inspector) carry the split through a resize.
        let fill = NSAutoresizingMaskOptions::ViewWidthSizable
            | NSAutoresizingMaskOptions::ViewHeightSizable;
        view.setAutoresizingMask(fill);
        let dock = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        dock.setAutoresizingMask(fill);
        dock.addSubview(&view);
        let container = PageContainer::new(mtm);
        container.addSubview(&dock);
        container.setHidden(true);
        // Keep the top edge pinned while the window resizes, until the
        // next frame's set_frame lands; otherwise an unflipped parent
        // drags the page down with its bottom edge for that frame.
        container.setAutoresizingMask(if parent.isFlipped() {
            NSAutoresizingMaskOptions::ViewMaxYMargin
        } else {
            NSAutoresizingMaskOptions::ViewMinYMargin
        });

        let events = Rc::new(events);
        let gesture = Rc::new(Cell::new(None));
        let navigation = Rc::new(RefCell::new(NavState::default()));
        let delegate =
            Delegate::new(Rc::downgrade(&events), gesture.clone(), navigation.clone(), mtm);
        unsafe {
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            for key in KVO_KEYS {
                view.addObserver_forKeyPath_options_context(
                    &delegate,
                    &NSString::from_str(key),
                    NSKeyValueObservingOptions::New,
                    kvo_context(),
                );
            }
        }
        // Last subview, so it draws above gpui's Metal layer and AppKit
        // hit-testing reaches it first (outside its holes).
        parent.addSubview(&container);

        let pane_focused = Rc::new(Cell::new(false));
        PAGES.with(|pages| {
            pages.borrow_mut().push(PageEntry {
                view: Retained::as_ptr(&view) as usize,
                pane_focused: pane_focused.clone(),
                gesture,
                events: Rc::downgrade(&events),
                container: container.clone(),
            })
        });
        let this = Self { view, container, dock, delegate, _events: events, pane_focused, navigation };
        if !url.is_empty() {
            this.load(url);
        }
        Ok(this)
    }

    /// Places the view at `bounds`, in gpui window coordinates (logical
    /// points, top-left origin), which are the parent view's points.
    /// `_window` is part of the interface; the parent's own bounds and
    /// `isFlipped` are what AppKit positions against, so those are used.
    /// The page's holes follow: it is recut if the move changed them.
    pub(crate) fn set_frame(&self, bounds: Bounds<Pixels>, _window: &Window) {
        let Some(parent) = (unsafe { self.container.superview() }) else {
            return;
        };
        let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let y = if parent.isFlipped() {
            y
        } else {
            flip_y(y, h, parent.bounds().size.height as f32)
        };
        let size = NSSize::new(w as f64, h as f64);
        self.container
            .setFrame(NSRect::new(NSPoint::new(x as f64, y as f64), size));
        // Only the container is sized from gpui. The dock view fills
        // it; the page fills the dock view unless WebKit has docked the
        // inspector beside it, when WebKit lays both out ([`page_sizer`]).
        let fill = NSRect::new(NSPoint::new(0.0, 0.0), size);
        if self.dock.frame() != fill {
            self.dock.setFrame(fill);
        }
        if page_sizer(self.something_beside_page()) == PageSizer::Us && self.view.frame() != fill {
            self.view.setFrame(fill);
        }
        let page = (f32::from(bounds.origin.x), f32::from(bounds.origin.y), w, h);
        self.container.ivars().page.set(Some(page));
        self.container.refresh_mask();
    }

    pub(crate) fn set_visible(&self, visible: bool) {
        if visible {
            self.container.setHidden(false);
        } else {
            self.hide();
        }
    }

    /// Hides the page, first handing the keyboard back to gpui's view if
    /// the page had it (left to AppKit, it goes to whatever the next key
    /// view is). Returns whether it had it, so it can be given back.
    pub(crate) fn hide(&self) -> bool {
        let had_focus = self.release_focus();
        self.container.setHidden(true);
        had_focus
    }

    /// Whether gpui's focus is on this page's side of its tab (in the
    /// tab, not its address bar): an input to the key monitor's
    /// [`route_key`]. Only a flag; giving up the first responder is
    /// [`Self::release_focus`].
    pub(crate) fn set_pane_focused(&self, focused: bool) {
        self.pane_focused.set(focused);
    }

    /// Whether anything sits beside the page in its dock view: only
    /// WebKit's docked inspector ever does. Public API only, so it is
    /// cheap enough for every frame.
    fn something_beside_page(&self) -> bool {
        self.dock
            .subviews()
            .iter()
            .any(|v| !ptr::eq(Retained::as_ptr(&v), Retained::as_ptr(&self.view).cast::<NSView>()))
    }

    /// If the page or a docked inspector (anything in the container)
    /// has the keyboard, give it to gpui's view, or gpui gets no keys
    /// until the user clicks.
    pub(crate) fn release_focus(&self) -> bool {
        let Some(window) = self.view.window() else {
            return false;
        };
        let page_has_focus = window
            .firstResponder()
            .and_then(|r| r.downcast::<NSView>().ok())
            .is_some_and(|v| v.isDescendantOf(&self.container));
        if page_has_focus {
            // gpui's view, not the container.
            let parent = unsafe { self.container.superview() };
            window.makeFirstResponder(parent.as_deref().map(|p| &**p));
        }
        page_has_focus
    }

    /// The number of the latest navigation here: one the pane started
    /// (`load`, `reload`, `back`, `forward`) or WebKit did (a page's
    /// own included). `on_failed` carries the number of the navigation
    /// that failed ([`Navigations`]).
    pub(crate) fn navigation(&self) -> u64 {
        self.navigation.borrow().numbers.current()
    }

    /// `nav`: the `WKNavigation` WebKit returned, if any.
    fn begin_navigation(&self, nav: Option<Retained<WKNavigation>>) {
        self.navigation.borrow_mut().begin(nav);
    }

    /// Loads an absolute URL. One NSURL can't parse is reported through
    /// `on_failed`.
    pub(crate) fn load(&self, url: &str) {
        match NSURL::URLWithString(&NSString::from_str(url)) {
            Some(ns_url) => {
                let request = NSURLRequest::requestWithURL(&ns_url);
                let nav = unsafe { self.view.loadRequest(&request) };
                self.begin_navigation(nav);
            }
            None => {
                self.begin_navigation(None);
                let url = url.to_string();
                let navigation = self.navigation();
                self.delegate.post(move |e| {
                    (e.on_failed)(Some(url), "not a valid address".to_string(), navigation)
                });
            }
        }
    }

    pub(crate) fn back(&self) {
        let nav = unsafe { self.view.goBack() };
        self.begin_navigation(nav);
    }

    pub(crate) fn forward(&self) {
        let nav = unsafe { self.view.goForward() };
        self.begin_navigation(nav);
    }

    pub(crate) fn reload(&self) {
        let nav = unsafe { self.view.reload() };
        self.begin_navigation(nav);
    }

    pub(crate) fn stop(&self) {
        unsafe { self.view.stopLoading() };
    }

    /// Gives the page keyboard focus.
    pub(crate) fn focus(&self) {
        if let Some(window) = self.view.window() {
            window.makeFirstResponder(Some(&self.view));
        }
    }

    pub(crate) fn can_go_back(&self) -> bool {
        unsafe { self.view.canGoBack() }
    }

    pub(crate) fn can_go_forward(&self) -> bool {
        unsafe { self.view.canGoForward() }
    }

    /// The page's `_WKInspector` (private; see the module docs), or
    /// `None` where WebKit lacks the API or has no inspector for it.
    fn inspector(&self) -> Option<Retained<AnyObject>> {
        if !inspector_available()
            || !self.view.respondsToSelector(sel!(_inspector))
            || !has_method(self.view.class(), sel!(_inspector), Returns::Object)
        {
            return None;
        }
        // SAFETY: answered above; `-[WKWebView _inspector]` takes no
        // arguments and returns an object or nil (`@16@0:8`).
        unsafe { msg_send![&*self.view, _inspector] }
    }

    /// Whether the page's Web Inspector is open, in its own window or
    /// docked. `false` where the API is missing.
    pub(crate) fn inspector_visible(&self) -> bool {
        self.inspector()
            .filter(|i| responds(i, sel!(isVisible), Returns::Bool))
            // SAFETY: answered; `isVisible` returns a BOOL (`B16@0:8`).
            .is_some_and(|i| unsafe { msg_send![&*i, isVisible] })
    }

    /// The Developer tools button: closes the page's Web Inspector if it
    /// is open, else shows it. WebKit opens it docked or in its own
    /// window from its own memory; the pane then moves it to the
    /// user's placement once (`settle_inspector` in `mod.rs`). Closing
    /// one that has the keyboard hands the keyboard to gpui's view
    /// first; returns whether it had it. A no-op where the API is
    /// missing (the button is hidden then).
    pub(crate) fn toggle_inspector(&self) -> bool {
        let Some(inspector) = self.inspector() else {
            return false;
        };
        if self.inspector_visible() {
            let had_focus = self.inspector_has_focus() && self.release_focus();
            if responds(&inspector, sel!(close), Returns::Nothing) {
                // SAFETY: answered; `close` takes and returns nothing.
                let _: () = unsafe { msg_send![&*inspector, close] };
            }
            had_focus
        } else {
            if responds(&inspector, sel!(show), Returns::Nothing) {
                // SAFETY: answered; `show` takes and returns nothing.
                let _: () = unsafe { msg_send![&*inspector, show] };
            }
            false
        }
    }

    /// The inspector's own web view (`-[_WKInspector inspectorWebView]`),
    /// if WebKit answers it and it is a `WKWebView`. Received as any
    /// object and checked with `isKindOfClass:` before any NSView
    /// message is sent to it: anything else is `None`, never a
    /// mistyped message.
    fn inspector_web_view(&self) -> Option<Option<Retained<WKWebView>>> {
        let inspector = self
            .inspector()
            .filter(|i| responds(i, sel!(inspectorWebView), Returns::Object))?;
        // SAFETY: answered; `inspectorWebView` takes no arguments and
        // returns an object or nil (`@16@0:8`).
        let view: Option<Retained<AnyObject>> = unsafe { msg_send![&*inspector, inspectorWebView] };
        match view {
            None => Some(None),
            Some(view) => view.downcast::<WKWebView>().ok().map(Some),
        }
    }

    /// Where the page's inspector is ([`InspectorPlace`]): docked when
    /// its web view is in the page's window, beside the page (in its
    /// dock view), on the side its frame says ([`dock_side`]; the dock
    /// view is unflipped, as WebKit's split assumes).
    pub(crate) fn inspector_place(&self) -> InspectorPlace {
        let Some(view) = self.inspector_web_view() else {
            return InspectorPlace::Unsupported;
        };
        let Some(view) = view else {
            return InspectorPlace::NotPlaced;
        };
        let same_window = view
            .window()
            .map(|w| self.view.window().is_some_and(|ours| ptr::eq(&*ours, &*w)));
        let beside_page = unsafe { view.superview() }
            .is_some_and(|s| ptr::eq(Retained::as_ptr(&s), Retained::as_ptr(&self.dock)));
        let rect = |r: NSRect| (r.origin.x, r.origin.y, r.size.width, r.size.height);
        let side = dock_side(rect(view.frame()), rect(self.view.frame()));
        place_of(same_window, beside_page, side)
    }

    /// Whether the inspector, docked beside the page, holds the
    /// window's keyboard.
    pub(crate) fn inspector_has_focus(&self) -> bool {
        let Some(Some(view)) = self.inspector_web_view() else {
            return false;
        };
        view.window()
            .and_then(|w| w.firstResponder())
            .and_then(|r| r.downcast::<NSView>().ok())
            .is_some_and(|r| r.isDescendantOf(&view) && r.isDescendantOf(&self.container))
    }

    /// Moves the open inspector ([`InspectorMove`]). Each way is
    /// checked first and is a no-op where WebKit lacks it. WebKit
    /// refuses to dock beside a page smaller than 500 × 334 pt, and it
    /// then stays where it is.
    pub(crate) fn move_inspector(&self, to: InspectorMove) {
        let Some(inspector) = self.inspector() else {
            return;
        };
        match to {
            InspectorMove::AttachBottom => {
                if responds(&inspector, sel!(attach), Returns::Nothing) {
                    // SAFETY: answered; `attach` takes and returns
                    // nothing (WebKit docks it at the bottom).
                    let _: () = unsafe { msg_send![&*inspector, attach] };
                }
            }
            InspectorMove::Detach => {
                if responds(&inspector, sel!(detach), Returns::Nothing) {
                    // SAFETY: answered; `detach` takes and returns nothing.
                    let _: () = unsafe { msg_send![&*inspector, detach] };
                }
            }
            InspectorMove::Dock(side) => {
                // No `_WKInspector` method docks on a side; the
                // inspector's own dock buttons call this in its page.
                // Public API (evaluateJavaScript) into the inspector's
                // page; the script checks the host function exists, so
                // a WebKit without it does nothing (no exception
                // reaches us either way: errors go to the absent
                // completion handler).
                let Some(Some(view)) = self.inspector_web_view() else {
                    return;
                };
                let script = dock_side_script(side);
                unsafe { view.evaluateJavaScript_completionHandler(&NSString::from_str(&script), None) };
            }
        }
    }

    /// After the inspector left the page's window or closed while it
    /// had the keyboard, AppKit leaves the window itself as first
    /// responder and gpui gets no keys; give them back to gpui's view.
    /// Does nothing while a view holds the keyboard.
    pub(crate) fn recover_focus(&self) {
        let Some(window) = self.view.window() else {
            return;
        };
        let stranded = window.firstResponder().is_none_or(|r| {
            ptr::eq(Retained::as_ptr(&r), Retained::as_ptr(&window).cast::<NSResponder>())
        });
        if stranded {
            let parent = unsafe { self.container.superview() };
            window.makeFirstResponder(parent.as_deref().map(|p| &**p));
        }
    }

    /// Closes the page's inspector if it is open or connected: the
    /// inspector belongs to this view, which is going away.
    fn close_inspector(&self) {
        let Some(inspector) = self.inspector() else {
            return;
        };
        let connected = responds(&inspector, sel!(isConnected), Returns::Bool)
            // SAFETY: answered; `isConnected` returns a BOOL.
            && unsafe { msg_send![&*inspector, isConnected] };
        if (connected || self.inspector_visible())
            && responds(&inspector, sel!(close), Returns::Nothing)
        {
            // SAFETY: answered; `close` takes and returns nothing.
            let _: () = unsafe { msg_send![&*inspector, close] };
        }
    }
}

/// The script that asks the inspector's own page to dock on `side`, as
/// its toolbar's dock buttons do (`InspectorFrontendHost`, found in the
/// installed Web Inspector's Main.js), guarded so a page without it
/// does nothing.
fn dock_side_script(side: DockSide) -> String {
    let side = match side {
        DockSide::Bottom => "bottom",
        DockSide::Left => "left",
        DockSide::Right => "right",
    };
    format!(
        "(function(){{var h=window.InspectorFrontendHost;\
         if(h&&typeof h.requestSetDockSide==='function'\
         &&(typeof h.supportsDockSide!=='function'||h.supportsDockSide('{side}')))\
         h.requestSetDockSide('{side}');}})();"
    )
}

/// The window is minimized or the app is hidden (⌘H), as opposed to
/// merely covered by another window or on another Space: gpui reports
/// all of those as one `WindowVisibility::Hidden`.
pub(crate) fn window_is_minimized_or_hidden(window: &Window) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(view) = gpui_view(window) else {
        return false;
    };
    view.window().is_some_and(|w| w.isMiniaturized())
        || NSApplication::sharedApplication(mtm).isHidden()
}

impl Drop for NativeWebView {
    fn drop(&mut self) {
        // The keyboard goes back to gpui's view first (the page or a
        // docked inspector may hold it): removing the view that holds
        // it would leave the window itself as first responder.
        self.release_focus();
        // The inspector is this page's: it closes next, while the page
        // is still whole. The next view (the tab shown again) starts
        // with it closed.
        self.close_inspector();
        unsafe {
            for key in KVO_KEYS {
                self.view.removeObserver_forKeyPath_context(
                    &self.delegate,
                    &NSString::from_str(key),
                    kvo_context(),
                );
            }
            self.view.setNavigationDelegate(None);
            self.view.setUIDelegate(None);
            self.view.stopLoading();
        }
        let addr = Retained::as_ptr(&self.view) as usize;
        PAGES.with(|pages| pages.borrow_mut().retain(|p| p.view != addr));
        self.container.removeFromSuperview();
    }
}

#[cfg(test)]
mod tests {
    use objc2::ClassType as _;

    use super::{Delegate, PageContainer};

    /// Registering the class runs objc2's debug-build checks: the KVO
    /// override's type encoding must match NSObject's, and every delegate
    /// selector must exist in its protocol. A typo or a wrong
    /// `observeValueForKeyPath:` signature fails here, not in the app.
    #[test]
    #[cfg(debug_assertions)]
    fn delegate_class_registers() {
        assert_eq!(Delegate::class().name().to_str(), Ok("HarnessWebViewDelegate"));
    }

    /// Likewise for the page container: its `isFlipped` and `hitTest:`
    /// overrides must match NSView's signatures.
    #[test]
    #[cfg(debug_assertions)]
    fn container_class_registers() {
        assert_eq!(PageContainer::class().name().to_str(), Ok("HarnessPageContainer"));
    }

    /// The mask image CoreGraphics makes from a real conductor frame
    /// (no view or main thread needed): the padded frame size, gray +
    /// alpha premultiplied, holding [`inverted_alpha`]'s bytes, and
    /// made once per frame.
    #[test]
    fn a_conductor_frame_becomes_its_mask_image_once() {
        use std::sync::Arc;

        use objc2_core_graphics::{CGDataProvider, CGImage, CGImageAlphaInfo};

        use super::super::{SPRITE_PAD_PX, inverted_alpha};
        use super::{MASK_IMAGES, mask_image};
        use crate::conductor::scene::{FRAME_PX, Pose, render_frame};

        let bgra = render_frame(Pose::Rest, true, [0.36, 0.61, 1.0]);
        let buf = image::RgbaImage::from_raw(FRAME_PX, FRAME_PX, bgra.clone()).unwrap();
        let frame = Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buf)]));
        let made = mask_image(&frame).expect("CoreGraphics made the image");
        let side = FRAME_PX as usize + 2 * SPRITE_PAD_PX;
        assert_eq!(CGImage::width(Some(&made)), side);
        assert_eq!(CGImage::height(Some(&made)), side);
        assert_eq!(CGImage::bits_per_pixel(Some(&made)), 16);
        assert_eq!(CGImage::alpha_info(Some(&made)), CGImageAlphaInfo::PremultipliedLast);
        let provider = CGImage::data_provider(Some(&made)).unwrap();
        let bytes = CGDataProvider::data(Some(&provider)).unwrap().to_vec();
        let n = FRAME_PX as usize;
        assert_eq!(Some(bytes), inverted_alpha(&bgra, n, n));
        // Asked again (his next pass through the animation): the same
        // image, not a new one.
        let again = mask_image(&frame).unwrap();
        assert!(std::ptr::eq(&*made, &*again));
        assert_eq!(MASK_IMAGES.with(|c| c.borrow().len()), 1);
        // His frames re-rendered (a new accent): the old entry goes
        // when the next new frame is made.
        drop(frame);
        let buf = image::RgbaImage::from_raw(FRAME_PX, FRAME_PX, bgra).unwrap();
        let next = Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buf)]));
        mask_image(&next).unwrap();
        assert_eq!(MASK_IMAGES.with(|c| c.borrow().len()), 1);
    }

    /// The shape check every private message goes through, on methods
    /// whose shapes are known.
    #[test]
    fn private_messages_are_checked_for_their_shape() {
        use objc2::runtime::NSObject;
        use objc2::sel;

        use super::{Returns, has_method};
        let class = NSObject::class();
        assert!(has_method(class, sel!(description), Returns::Object));
        assert!(!has_method(class, sel!(description), Returns::Nothing));
        assert!(!has_method(class, sel!(description), Returns::Bool));
        assert!(has_method(class, sel!(isProxy), Returns::Bool));
        // One argument: not a message we would send bare.
        assert!(!has_method(class, sel!(respondsToSelector:), Returns::Bool));
        assert!(!has_method(class, sel!(harnessNoSuchMethod), Returns::Nothing));
    }

    /// The runtime check of the private inspector API, on the classes
    /// alone (no web view, no window). It must not panic or throw
    /// whatever this macOS has; the button's availability is exactly its
    /// verdict. Not asserted present: a future macOS may drop it.
    #[test]
    fn the_inspector_api_check_runs_without_a_web_view() {
        use super::{devtools_missing, inspector_available};
        let missing = devtools_missing();
        eprintln!("inspector API missing: {missing:?}");
        assert_eq!(inspector_available(), missing.is_none());
    }

    /// KVC's BOOL setter check for developer extras, on methods whose
    /// shapes are known: `-[NSView setHidden:]` takes one BOOL;
    /// `setFrameOrigin:` takes a struct; `isHidden` takes nothing.
    #[test]
    fn the_developer_extras_setter_must_take_one_bool() {
        use objc2::runtime::NSObject;
        use objc2::sel;
        use objc2_app_kit::NSView;
        use objc2_web_kit::WKPreferences;

        use super::{developer_extras_settable, takes_one_bool};
        assert!(takes_one_bool(NSView::class(), sel!(setHidden:)));
        assert!(!takes_one_bool(NSView::class(), sel!(setFrameOrigin:)));
        assert!(!takes_one_bool(NSView::class(), sel!(isHidden)));
        assert!(!takes_one_bool(NSView::class(), sel!(harnessNoSuchSetter:)));
        // No such key on NSObject: never set (KVC would raise).
        assert!(!developer_extras_settable(NSObject::class()));
        // On this WebKit: whatever it says, it must not panic; the
        // runtime probe (task 13 report) found `v20@0:8B16`.
        eprintln!(
            "developer extras settable: {}",
            developer_extras_settable(WKPreferences::class())
        );
    }

    /// The script that docks the inspector on a side names only that
    /// side, and checks the host function exists before calling it.
    #[test]
    fn the_dock_side_script_is_guarded() {
        use super::{DockSide, dock_side_script};
        let left = dock_side_script(DockSide::Left);
        assert!(left.contains("typeof h.requestSetDockSide==='function'"));
        assert!(left.contains("h.requestSetDockSide('left')"));
        assert!(!left.contains("right") && !left.contains("bottom"));
        assert!(dock_side_script(DockSide::Right).contains("requestSetDockSide('right')"));
    }
}
