//! Native WebKit view for the browser tab: a `WKWebView` added as a subview of
//! the gpui window's own NSView, positioned from gpui layout bounds.
//!
//! **Library choice: `objc2-web-kit`, not `wry`** (Task 5 spike). Both are
//! WebKit and both build against the `objc2` 0.6 already in the lockfile
//! (`wry` 0.55 bumps it 0.6.3 → 0.6.5, no second 0.6.x copy). `wry` was
//! dropped on interface fit, not on duplicates:
//! - It owns the `WKNavigationDelegate` and exposes no load-failure callback
//!   (no `didFailProvisionalNavigation`), which the tab needs for its
//!   "connection refused, Reload" state. Adding one means replacing its
//!   delegate, which breaks its own handlers.
//! - It has no back/forward/stop/can-go-back/can-go-forward, and no URL change
//!   signal for `pushState` (single-page apps); those need the raw
//!   `WKWebView` and KVO anyway.
//! - Its `WKWebView` subclass (`wry_web_view.rs`) makes `performKeyEquivalent:`
//!   return NO for every child web view, so ⌘-key events skip the page (its
//!   own FIXME: JS can't see them) and ⌘C/⌘V would hinge on a native Edit
//!   menu. The tab wants the page to get clipboard keys. It also overrides
//!   drag-and-drop.
//!
//! `objc2-web-kit` 0.3.2 adds one crate to the lockfile (its `objc2-app-kit`,
//! `block2` and `objc2-foundation` are already there through gpui_macos), and
//! gives the full delegate and KVO surface directly.
//!
//! **Navigation policy is fail-safe** (Task 5 review ruling): a page must not
//! be able to open local files at all, nor launch apps without a real user
//! gesture on it.
//! - `file:`, `javascript:` and unclassifiable URLs are never handed out.
//! - App schemes (`mailto:`, `vscode:`, `zed:` …) go to the system only for
//!   what passes as a link click (below) whose source frame is the main
//!   frame and whose target is the main frame or a new window. Everything
//!   else (a script's `location = …`, iframes, redirects, a link activation
//!   with no recent gesture) is ignored with a log line (scheme only). The
//!   click test is a heuristic, not proof the user clicked that link: it
//!   requires a real user gesture on the page within [`GESTURE_WINDOW`],
//!   so a script's `a.click()` inside that window still passes and can
//!   launch an app. Accepted cost: "open in app" redirect flows that
//!   weren't started by a click don't launch; "Open in default browser" is
//!   the way out.
//! - A "click" is a `LinkActivated` navigation within [`GESTURE_WINDOW`] of
//!   a real user gesture on that page ([`user_clicked`]). WebKit reports a
//!   script's `a.click()` as `LinkActivated` too, and the public
//!   `WKNavigationAction` API carries no gesture flag, so the key monitor
//!   (in `webview_mac.rs`) stamps each page's last gesture: a left
//!   mouse-down or mouse-up on it, or Return/Space while it has the keyboard (keyboard activation of a
//!   focused link or button). Known limits: a script click that runs within
//!   the window of a real gesture on the same page still counts, and so
//!   does any `LinkActivated` navigation right after typing Space or Return
//!   into the page.
//! - Downloads go out only from the main frame, and only http(s);
//!   `blob:`/`data:` downloads report "not supported" through `on_notice`
//!   (not a load failure: the page stays). `<a download>` goes only on a
//!   click, as above. A response the server marks as a download carries no
//!   navigation type, so it is judged by the main-frame navigation that
//!   fetched it, the last one the policy let load: it goes only if the
//!   main frame started that one within [`GESTURE_WINDOW`] of a real
//!   gesture on the page (a link, a form's button, a script answering the
//!   click) or the app started it (the address bar, a restore, a routed
//!   link, Reload, Back, Forward). An iframe's `target=_top` link never
//!   counts, click or not ([`user_started`]), as subframe downloads never
//!   go. "The app started it" is the view's own record, not WebKit's
//!   `sourceFrame`: the response belongs to the latest navigation, and
//!   that is one the app began (`loadRequest` and the like return its
//!   `WKNavigation`) until WebKit starts another ([`Navigations::began`]).
//!   A probe on macOS 27 (SDK 27.2) showed `loadRequest` reported with the
//!   main frame as its `sourceFrame`, like a page's own navigation, and a
//!   server redirect asking for policy again under the same
//!   `WKNavigation`, which the record keeps. A script's own navigation to
//!   an attachment is otherwise ignored. The default browser fetches the
//!   file again itself.
//! - `link_routing::open_external` also rate-limits to one open per second.
//! - New windows (each a tab here) need a user gesture:
//!   `javaScriptCanOpenWindowsAutomatically` is off (macOS defaults it on),
//!   and the pane opens at most one tab per page per second
//!   (`new_window_allowed` in `mod.rs`).
//!
//! **⌘-chords over a focused page: one app-wide local `NSEvent` monitor**
//! (Task 7), not a `performKeyEquivalent:` override. The dispatch order was
//! measured, not assumed: a Swift probe of this exact hierarchy (a parent
//! view whose `performKeyEquivalent:` never calls super, as gpui's doesn't,
//! with a `WKWebView` subview as first responder) shows AppKit offers a
//! ⌘-chord to a local monitor, then to gpui's view, then to the main menu,
//! and only then to the page as `keyDown:`. The page's own
//! `performKeyEquivalent:` never runs, so an override on it (or on a
//! container under gpui's view) would never be called. App chords therefore
//! already reached gpui; what broke was the other direction, gpui eating the
//! page's keys. The global ⌘C (copy diff lines) swallowed page copy, and with
//! gpui's focus left in the address bar (click it, then click the page)
//! ⌘V/⌘A/⌘← edited the address bar instead of the page.
//!
//! A chord is the page's only while the page holds AppKit's first responder
//! *and* gpui's focus is on the page's side of its tab: in the tab but not
//! in its address bar ([`route_key`]). gpui moving its focus never moves
//! AppKit's first responder (gpui's view takes it only at window creation
//! and on a simple-fullscreen switch, never on a click), so after ⌘⇧F
//! focused the tools panel's search box, or a click focused the address
//! bar, the page could still hold it and take their typing and ⌘C/⌘V. The
//! pane keeps the two in step:
//! - gpui's focus leaving the tab, or entering its address bar, hands the
//!   first responder back to gpui's view (`set_pane_focused` and
//!   `release_focus`, from focus-out and focus-in listeners);
//! - leaving the tab while the page had it also asks for the page to get it
//!   back once gpui's focus returns to the page's side without a click (Esc,
//!   the panel toggled off); returning to the address bar drops the request;
//! - a click into the page (the monitor also watches left mouse-downs, and
//!   stamps them as the page's last gesture) moves gpui's focus to the tab
//!   (`on_click`);
//! - activating a tab with a page (a tab click, ⌘1..9, a routed or Ports
//!   open, the restored active tab) puts gpui's focus on the tab and asks
//!   for the page to get the first responder (`activate_focus`), so it
//!   takes typing with no click. A blank tab focuses its address bar.
//!
//! Bindings without ⌘ (`ctrl-q`) are untouched: the monitor lets them by,
//! and gpui sees them first through its view's `performKeyEquivalent:` as
//! before. Plain typing never passes gpui's key equivalents at all; it goes
//! straight to the page's `keyDown:`.
//!
//! When it is the page's, the monitor:
//! - lets a chord from `shortcuts::app_chords` (Global scope, with ⌘, the
//!   user's rebindings applied; see [`set_app_shortcuts`]) through to gpui;
//! - hands any other ⌘-chord to the page's `performKeyEquivalent:`, so the
//!   page's script sees the `keydown` first, as in Safari, and gpui never
//!   sees it. WebKit sends a chord the page leaves alone back through
//!   `[NSApp sendEvent:]` as the same `NSEvent`; the probe saw the monitor
//!   get it a second time. The monitor recognizes it and sends the editing
//!   action (`copy:`, `paste:`, `cut:`, `selectAll:`, `undo:`, `redo:`) to
//!   the page, or offers any other chord to the main menu, then (untaken)
//!   back to AppKit's usual path, so ⌘` still cycles windows. The editing keys go
//!   as actions, not through the menu, because gpui's Undo/Redo menu items
//!   are gpui actions the page can't receive.
//!
//! The monitor exists for the life of the app, so dropping a view from
//! inside it (⌘W closing the tab) can't pull it out from under itself.
//!
//! **The conductor shows through the page** (Task 11). The page sits above
//! everything gpui draws, so the always-on conductor would vanish behind it
//! wherever they overlap, and hiding the page for him would blank it
//! constantly (he talks all the time). Instead the page is cut away where he
//! is. Each page lives in a container `NSView` of ours (`PageContainer`): the
//! container is what is added to gpui's view, framed, shown and hidden, and
//! the `WKWebView` fills it, so WebKit's own layers are never touched.
//! - **Rects.** Each frame, the conductor's wrapper element reports the laid
//!   out bounds of his bubble or badge and of his figure, with the sprite
//!   frame drawn there (gpui's `on_children_prepainted`), through
//!   [`set_punch_through`], in gpui window coordinates, per window; no
//!   conductor reports none. The report is an `Arc` and some rects, and an
//!   unchanged one (same rects, same picture id) costs a comparison. He
//!   prepaints after the page's slot, so a changed report recuts that
//!   window's pages right then, and `set_frame` recuts a page that moved
//!   from the last one. [`holes_in_page`] (and [`sprite_in_page`]) subtract
//!   the page's origin (the same top-left window coordinates `set_frame`
//!   takes; the container is flipped, so those are its own) and drop what
//!   misses the page: nothing on it, no mask, as before.
//! - **Mask.** The container's layer gets a `CAShapeLayer` mask: its bounds
//!   with the bubble or badge and his figure's rect cut out by the even-odd
//!   rule, rounded like the bubble and badge, converted with
//!   `convertRectToLayer:` rather than a guess at the layer's flip. It is
//!   redone only when [`mask_changed`] says so, with implicit animations
//!   off.
//! - **His outline** (Task 15). His frames are square pictures, mostly
//!   transparent, so a rect hole showed the tab's dark background around
//!   him: a black box on a white page. A sublayer of the shape fills his
//!   rect back in with his current frame's alpha inverted
//!   ([`inverted_alpha`]: the page stays where he is transparent and is cut
//!   where he is opaque). A mask sublayer composites over the shape and can
//!   only add alpha, which is why his rect stays a hole in the path for the
//!   image to fill. The image is made once per frame and cached by gpui's
//!   `ImageId` (an accent change re-renders his frames with new ids; dead
//!   ones are dropped). A new frame where he stands only swaps the layer's
//!   `contents` ([`mask_frame_changed`]). The rect is snapped to device
//!   pixels as gpui snaps the sprite ([`snap_to_device`]). The image is
//!   padded with page ([`SPRITE_PAD_PX`]) and its layer overhangs his rect
//!   to match ([`sprite_layer_rect`]), so the hole's and the image's
//!   anti-aliased edges never meet in a seam. An offscreen `CARenderer`
//!   probe of this exact layering, with the container geometry-flipped
//!   (as AppKit flips it for a flipped view) and not, showed the image
//!   upright, the hole where it belongs and no seam. He is never drawn
//!   mirrored, so the image is never mirrored either. If the image can't
//!   be made, his whole rect is cut, as before. Where he is partly
//!   transparent (his edge, the shadow under his podium), the page is
//!   partly cut and gpui's drawing shows through in proportion. That
//!   drawing is him over the tab's background, not over the page, so his
//!   edge carries a faint dark fringe.
//! - **Tooltips** (Task 16). The browser toolbar's tooltips hang down over
//!   the page, so they are cut out too, as a second source of holes
//!   ([`HoleSources`], [`set_tooltip_hole`]): each source replaces only its
//!   own, the conductor's every frame and the tooltip's every frame the
//!   page's slot paints (none once it hides), and a change recuts the
//!   window's pages as his does. A tooltip's hole is cut clear of his
//!   holes and his figure's layer, so the even-odd rule never cancels two
//!   where they would overlap ([`HoleSources::combined`]).
//! - **Pointer.** The container's `hitTest:` answers nil inside a hole or
//!   anywhere in his rect, transparent corners included
//!   ([`PageMask::hit`]), so AppKit hands a click, drag or scroll there to
//!   gpui's view and he is as easy to grab or click over the page as
//!   before. The monitor's `page_hit` asks this same hit test, so a click
//!   there never counts as a page click (no gesture stamp, no focus move
//!   to the tab). `hitTest:` doesn't steer tracking areas, so WebKit may
//!   still see the mouse move over a hole (its hover effects, its cursor).
//!
//! **Developer tools: WebKit's Web Inspector, through private API** (Task
//! 12). WebKit has no public API to open the inspector or to offer Inspect
//! Element, so two private pieces are used, each found at runtime:
//! - **Inspect Element** in the page's context menu: the WKPreferences key
//!   `developerExtrasEnabled`, set through KVC (`setValue:forKey:`, which
//!   finds `_setDeveloperExtrasEnabled:`) on the configuration's
//!   preferences before the view is made, as WebKit-based apps commonly do.
//!   KVC raises `NSUndefinedKeyException` for an unknown key, and an ObjC
//!   exception must not unwind through Rust, so the key is validated
//!   instead of caught: it is set only if KVC's setter search
//!   (`setDeveloperExtrasEnabled:`, then `_setDeveloperExtrasEnabled:`)
//!   finds a method and that method takes one BOOL (three arguments, the
//!   third encoded `B` or `c`; `v20@0:8B16` here)
//!   ([`developer_extras_settable`]).
//! - **The address bar's Developer tools button**: `-[WKWebView _inspector]`
//!   returns the page's `_WKInspector`, whose `show`, `close`, `isVisible`
//!   (and, optionally, `isConnected`, `inspectorWebView`, `attach`,
//!   `detach`) were
//!   found by introspecting the runtime on macOS 27.3, not guessed.
//!   [`inspector_available`] checks once, on the classes, that each needed
//!   method exists with the shape we send it (no arguments; returns
//!   nothing, a BOOL or an object: [`has_method`]); every call checks its
//!   method again on the object it is sent to. Missing anything, the button
//!   hides and the app logs it once.
//!
//! A third private piece is a delegate method, not a message we send:
//! WebKit calls `_webView:navigation:didSameDocumentNavigation:` on a
//! navigation delegate that implements it, the only signal that tells a
//! single-page app's `pushState` from the URL falling back after a failed
//! load (`NativeEvents::on_commit`). Implementing it sends nothing.
//!
//! Acceptable because the app ships as a DMG and through Homebrew, not the
//! Mac App Store, whose review rejects private API. It degrades rather than
//! breaks: on a macOS that renamed or dropped any of it, Inspect Element
//! and/or the button are simply absent; no message is ever sent that the
//! object doesn't answer, so nothing crashes or throws. `isInspectable`
//! stays on, so Safari's Develop menu still attaches either way.
//!
//! The inspector is the page's: dropping the view (the tab hidden or
//! closed, see `mod.rs`) closes it first, and the page shown again starts
//! with it closed (it doesn't reopen on its own).
//!
//! **Docked inside the tab** (Task 13). WebKit docks the inspector beside
//! its *attachment view*, which defaults to the page's `WKWebView` itself
//! (`-[WKWebView _inspectorAttachmentView]` falls back to the view; we
//! never call `_setInspectorAttachmentView:`). It adds the inspector's web
//! view to the attachment view's superview and splits that superview's
//! bounds between the two. So the page sits in a **dock view** of ours, a
//! plain NSView filling the container: the inspector docks in there,
//! inside `PageContainer`, so hiding the container for an overlay, the
//! conductor's mask and the container's hole hit test all cover it too.
//! Pointing the attachment at the container instead would put the
//! inspector in gpui's view (outside the mask) and have WebKit reframe the
//! container that `set_frame` places. The dock view is **unflipped**
//! because WebKit's split assumes it: bottom docking puts the inspector at
//! y = 0 and the page above it, which in the flipped container would draw
//! the inspector at the top.
//!
//! **Who sizes what.** `set_frame` sizes the container from gpui and the
//! dock view to fill it. The page fills the dock view only while nothing
//! sits beside it there ([`page_sizer`]; read every frame from the dock
//! view's subviews, public API). With the inspector docked, WebKit owns
//! both frames. A container resize then autoresizes the dock view, the
//! page (width and height sizable) and the inspector (WebKit's own masks:
//! bottom = width-sizable + flexible top margin, right = height-sizable +
//! flexible left margin, left = height-sizable + flexible right margin),
//! which keeps the split; WebKit also watches the page's frame
//! (`NSViewFrameDidChangeNotification`) and re-applies its size limits on
//! the next turn of the main queue, keeping the inspector's height or
//! width. No proportional re-split of ours is needed.
//!
//! **Placement.** `mod.rs` moves a newly opened inspector once to the
//! user's placement (bottom by default; [`InspectorMove`]):
//! `-[_WKInspector attach]` docks at the bottom, `detach` pops it out, and
//! left/right go through the inspector's own page:
//! `InspectorFrontendHost.requestSetDockSide('left'|'right')`, which its
//! toolbar's dock buttons call, run with public `evaluateJavaScript:` and
//! guarded in the script itself. Where it is is read from AppKit
//! ([`InspectorPlace`]): `inspectorWebView` (received as any object and
//! checked to be a `WKWebView` before any view message), its window, its
//! superview (our dock view or not) and its frame against the page's
//! ([`dock_side`]). A later move from its toolbar is remembered.
//!
//! **Assumptions** (from WebKit's source, `main` as of 2026-11, and a
//! runtime probe on macOS 27.3; not observed on screen), each with what
//! happens if it is wrong:
//! - The attachment view defaults to the page and the inspector is added
//!   to its superview, split by frames in an unflipped superview. If not,
//!   [`InspectorPlace::DockedElsewhere`] (in our window, not beside the
//!   page) moves it to its own window once and logs it; a split read the
//!   other way round shows as an unknown side (never remembered).
//! - WebKit follows the container's size through autoresizing and its
//!   frame observer. If not, the page and inspector keep their sizes
//!   until WebKit's next layout (a window resize ends in one through its
//!   `contentLayoutRect` observer); the fix would be re-splitting here.
//! - `attach` docks at the bottom (its C++ default) and does nothing when
//!   the page is under 500 pt wide or 334 pt tall; the inspector then
//!   stays in its window, and the pane doesn't try again.
//! - `requestSetDockSide` exists on the inspector page's
//!   `InspectorFrontendHost` (the installed Web Inspector's Main.js calls
//!   it so). A script that runs before that page is ready does nothing, so
//!   the pane asks again on the next few polls while it hasn't docked
//!   (`DOCK_RETRIES` in `mod.rs`). If the function is gone, the inspector
//!   stays where WebKit opened it (WebKit also remembers its last side
//!   itself).
//! - Only WebKit's docked inspector is ever beside the page in the dock
//!   view: `something_beside_page` counts *any* other subview, hidden ones
//!   included, as "WebKit sizes the page". If something else lands there
//!   (a WebKit that leaves a hidden view behind), the page is not refilled
//!   by us until it goes.
//! - Our page uses autoresizing, not Auto Layout, so WebKit's newer Auto
//!   Layout path (`WKInspectorAttachmentContainerView`, in WebKit `main`
//!   but absent on 27.3) shouldn't apply. If a future WebKit wrapped the
//!   page anyway, the page would leave our dock view (unsized by us) and
//!   the inspector would no longer be its sibling there: that reads as
//!   [`InspectorPlace::DockedElsewhere`] and the inspector is detached
//!   into its own window; WebKit then puts the page back.
//! - Removing the view holding the keyboard (the inspector closing or
//!   popping out) leaves the window itself first responder; the pane then
//!   hands it to gpui's view (`recover_focus`), and the toggle and `Drop`
//!   hand it over before closing.
//!
//! **Keys and clicks.** The key monitor acts on events inside a page of
//! ours, and on an inspector docked in one of our containers
//! ([`monitor_target`]); an inspector in its own window is left alone.
//! Docked, the inspector shares the gpui window, whose view sees ⌘-chords
//! before the first responder, so the monitor forwards its non-app
//! ⌘-chords to it as it does a page's (⌘C/⌘V/⌘A act in the inspector,
//! app shortcuts like ⌘W still reach the app). A click in it moves gpui's
//! focus to the tab, so leaving the tab takes the keyboard back, but it is
//! never a page gesture (no stamp: it can't let a page open an app or a
//! download). WebKit also makes it first responder when it docks, with no
//! click (Inspect Element, the pane's own move); the pane's poll then
//! moves gpui's focus to the tab the same way. Plain typing goes straight
//! to it as first responder.

// Most helpers below (key routing, inspector docking, gesture and download
// rules, sprite masks) serve the `WKWebView`; WebView2 does that work itself
// and shares only the navigation rules. They stay compiled, and tested, on
// every platform. `webview_win.rs` turns the lint back on for itself.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::cell::RefCell;
use std::time::{Duration, Instant};

use crate::link_routing;
use crate::shortcuts::Chord;

thread_local! {
    /// What `shortcuts::app_chords` gave for the installed keymap.
    static APP_CHORDS: RefCell<Vec<Chord>> = const { RefCell::new(Vec::new()) };
}

/// The ⌘-chords that reach the app while a page has the keyboard. Called
/// whenever the keymap is (re)installed, so rebindings apply over pages too.
pub(crate) fn set_app_shortcuts(chords: Vec<Chord>) {
    APP_CHORDS.with(|c| *c.borrow_mut() = chords);
}

/// Where the key monitor sends a keyDown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyRoute {
    /// AppKit's usual path: gpui's view first, then the menu, then the
    /// first responder.
    AsUsual,
    /// The page's `performKeyEquivalent:`, never gpui.
    Page,
}

/// The monitor's routing decision. A ⌘-chord goes to the page only when the
/// page has AppKit's keyboard (`page_has_keyboard`) *and* gpui's focus is on
/// the page's side of its tab, in the tab but not its address bar
/// (`page_has_gpui_focus`), and it isn't one of the app's chords. gpui
/// moving its focus never moves AppKit's first responder, so the page can
/// still hold it after ⌘⇧F (say) focused the tools panel's search box, or a
/// click focused the address bar; the second input keeps the page from
/// taking their keys.
pub(crate) fn route_key(
    page_has_keyboard: bool,
    page_has_gpui_focus: bool,
    command: bool,
    app_chord: bool,
) -> KeyRoute {
    if page_has_keyboard && page_has_gpui_focus && command && !app_chord {
        KeyRoute::Page
    } else {
        KeyRoute::AsUsual
    }
}

/// What the key monitor acts for, found in a view's chain: a view and its
/// superviews, nearest first (by address).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MonitorTarget {
    /// One of our registered pages, at this index of the chain.
    Page(usize),
    /// A Web Inspector docked inside one of our page containers: the
    /// index of its web view (the outermost `WKWebView` below the
    /// container) in the chain.
    Inspector(usize),
}

/// Which of our views the key monitor acts for, given `chain` (a view and
/// its superviews, nearest first, by address), which of them are
/// `WKWebView`s (`web_views`, parallel to `chain`), the registered pages'
/// web views (`pages`) and their containers (`containers`).
/// - Inside one of our pages: that page (its keys, clicks and gestures).
/// - Inside one of our containers but no page: an inspector WebKit docked
///   beside the page. Its ⌘-chords are forwarded to it as a page's are
///   (gpui's view would otherwise take ⌘C/⌘V first), and a click in it
///   moves gpui's focus to the tab, but it never counts as a page gesture.
/// - Anything else (an inspector in its own window, gpui's own views):
///   nothing; it goes on untouched.
pub(crate) fn monitor_target(
    chain: &[usize],
    web_views: &[bool],
    pages: &[usize],
    containers: &[usize],
) -> Option<MonitorTarget> {
    if let Some(at) = chain.iter().position(|view| pages.contains(view)) {
        return Some(MonitorTarget::Page(at));
    }
    let container = chain.iter().position(|view| containers.contains(view))?;
    (0..container)
        .rev()
        .find(|&i| web_views.get(i).copied().unwrap_or(false))
        .map(MonitorTarget::Inspector)
}

/// A side WebKit can dock its inspector on, beside the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockSide {
    Bottom,
    Left,
    Right,
}

/// A view's frame in its superview: x, y, width, height.
pub(crate) type ViewFrame = (f64, f64, f64, f64);

/// Which side of the page a docked inspector is on, from both frames in
/// their shared (unflipped, bottom-left origin) superview: wholly left of
/// the page, wholly right of it, or wholly under it. `None` while they
/// overlap (WebKit mid-move), or for anything else.
pub(crate) fn dock_side(inspector: ViewFrame, page: ViewFrame) -> Option<DockSide> {
    const SLACK: f64 = 0.5;
    let (ix, iy, iw, ih) = inspector;
    let (px, py, pw, _) = page;
    if iw <= 0.0 || ih <= 0.0 {
        None
    } else if ix + iw <= px + SLACK {
        Some(DockSide::Left)
    } else if ix >= px + pw - SLACK {
        Some(DockSide::Right)
    } else if iy + ih <= py + SLACK {
        Some(DockSide::Bottom)
    } else {
        None
    }
}

/// Where a page's Web Inspector is, as far as AppKit can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InspectorPlace {
    /// WebKit can't say (`inspectorWebView` is missing, or isn't a web
    /// view).
    Unsupported,
    /// Its view isn't in a window yet.
    NotPlaced,
    /// Docked beside the page, inside the page's container; `None` while
    /// the side can't be read ([`dock_side`]).
    Docked(Option<DockSide>),
    /// In the page's window but not beside the page: WebKit docked it
    /// somewhere other than our container. Never expected (the page is
    /// WebKit's attachment view); moved to its own window.
    DockedElsewhere,
    /// In a window of its own.
    OwnWindow,
}

/// [`InspectorPlace`] from what AppKit says of the inspector's web view:
/// whether its window is the page's (`None`: no window), whether it is a
/// sibling of the page (same superview), and the side [`dock_side`] reads.
pub(crate) fn place_of(
    same_window: Option<bool>,
    beside_page: bool,
    side: Option<DockSide>,
) -> InspectorPlace {
    match same_window {
        None => InspectorPlace::NotPlaced,
        Some(false) => InspectorPlace::OwnWindow,
        Some(true) if beside_page => InspectorPlace::Docked(side),
        Some(true) => InspectorPlace::DockedElsewhere,
    }
}

/// Who sets the page's frame inside its container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageSizer {
    /// We do: the page fills the container (no inspector docked).
    Us,
    /// WebKit does: it splits the container between the page and a docked
    /// inspector, and follows the container's size on its own (autoresizing
    /// masks, then its frame-change observer re-applies its limits), so
    /// setting the page's frame would fight it.
    WebKit,
}

/// [`PageSizer`] from whether anything sits beside the page in its dock
/// view (only WebKit's docked inspector ever does).
pub(crate) fn page_sizer(something_beside_page: bool) -> PageSizer {
    if something_beside_page {
        PageSizer::WebKit
    } else {
        PageSizer::Us
    }
}

/// How the pane moves an inspector that just opened elsewhere than the
/// user's placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InspectorMove {
    /// `-[_WKInspector attach]`: docked at the bottom.
    AttachBottom,
    /// Docked on the left or right, through the inspector's own dock
    /// request (its toolbar's buttons do the same).
    Dock(DockSide),
    /// `-[_WKInspector detach]`: its own window.
    Detach,
}

/// The catalog's name (`t`, `]`, `down`) for the key of a ⌘-chord. `chars`
/// is what the key types with ⌘ alone (`charactersByApplyingModifiers:`),
/// which is the layout's command keys (QWERTY for Dvorak-QWERTY⌘) and leaves
/// out shift (`]`, not `}`). When that isn't ASCII (a Cyrillic or Greek
/// layout), the key's US position names it, as gpui does for such layouts.
/// `None` for a key neither can name: never an app shortcut.
pub(crate) fn chord_key(chars: &str, key_code: u16) -> Option<String> {
    let mut it = chars.chars();
    let named = match (it.next(), it.next()) {
        (Some(c), None) => match c {
            '\u{f700}' => Some("up"),
            '\u{f701}' => Some("down"),
            '\u{f702}' => Some("left"),
            '\u{f703}' => Some("right"),
            '\u{f728}' => Some("delete"),
            '\r' | '\u{3}' => Some("enter"),
            '\t' | '\u{19}' => Some("tab"),
            '\u{1b}' => Some("escape"),
            '\u{7f}' => Some("backspace"),
            ' ' => Some("space"),
            c if c.is_ascii_graphic() => return Some(c.to_ascii_lowercase().to_string()),
            _ => None,
        },
        _ => None,
    };
    named.or_else(|| us_key(key_code)).map(str::to_string)
}

/// The ways the ⌘-chord being pressed can be written. The catalog writes ⇧
/// with a non-letter as the base key plus shift (`cmd-shift-]`); gpui reads
/// such a keypress as the shifted character without shift (`cmd-}`), and
/// that is how a chord rebound by pressing it is stored. Both, so either
/// matches; letters keep shift in both, so they get one. `chars` is what the
/// key types with ⌘ alone, `shifted` with ⌘⇧. The first is the catalog form.
pub(crate) fn event_chords(
    chars: &str,
    shifted: &str,
    key_code: u16,
    cmd: bool,
    shift: bool,
    alt: bool,
    ctrl: bool,
) -> Vec<Chord> {
    let mut out = Vec::new();
    if let Some(key) = chord_key(chars, key_code) {
        out.push(Chord::new(&key, cmd, shift, alt, ctrl));
    }
    let mut it = shifted.chars();
    if shift
        && let (Some(c), None) = (it.next(), it.next())
        && c.is_ascii_graphic()
        && !c.is_ascii_alphabetic()
    {
        out.push(Chord::new(&c.to_string(), cmd, false, alt, ctrl));
    }
    out
}

/// The US-layout character of a virtual key code (`kVK_ANSI_*`).
fn us_key(key_code: u16) -> Option<&'static str> {
    const KEYS: [(u16, &str); 47] = [
        (0, "a"), (1, "s"), (2, "d"), (3, "f"), (4, "h"), (5, "g"), (6, "z"), (7, "x"),
        (8, "c"), (9, "v"), (11, "b"), (12, "q"), (13, "w"), (14, "e"), (15, "r"),
        (16, "y"), (17, "t"), (18, "1"), (19, "2"), (20, "3"), (21, "4"), (22, "6"),
        (23, "5"), (24, "="), (25, "9"), (26, "7"), (27, "-"), (28, "8"), (29, "0"),
        (30, "]"), (31, "o"), (32, "u"), (33, "["), (34, "i"), (35, "p"), (37, "l"),
        (38, "j"), (39, "'"), (40, "k"), (41, ";"), (42, "\\"), (43, ","), (44, "/"),
        (45, "n"), (46, "m"), (47, "."), (50, "`"),
    ];
    KEYS.iter().find(|(code, _)| *code == key_code).map(|(_, key)| *key)
}

/// Callbacks from the page, owned by the [`NativeWebView`] that runs them.
///
/// Every callback but `on_new_window` and `open_external` is posted to the
/// main dispatch queue, never run inline. KVO fires synchronously inside our
/// own `load`/`reload` calls, so an inline callback that updated the gpui
/// entity calling `load` would re-borrow it and panic. Callbacks queued when
/// the view is dropped are discarded.
pub(crate) struct NativeEvents {
    /// The page title; empty when the page has none.
    pub on_title: Box<dyn Fn(String)>,
    /// The page URL, including `pushState` changes. It also moves to an
    /// address WebKit is only trying (and falls back if that fails), so it
    /// is not a visit: see `on_commit`.
    pub on_url: Box<dyn Fn(String)>,
    /// The page is now at this URL for real: a top-level navigation
    /// committed (`didCommitNavigation`; `false`), or the document changed
    /// its URL in place (`pushState`, `replaceState`, back or forward
    /// between those, a `#fragment`; `true`, the same document, whose title
    /// is still its own), as WebKit's private same-document callback
    /// reports it (see the module docs). Never the URL falling back after a
    /// failed load. What browsing history records.
    pub on_commit: Box<dyn Fn(String, bool)>,
    pub on_loading: Box<dyn Fn(bool)>,
    /// A page load failed: the URL that failed, when WebKit names it (the
    /// view's own URL has already fallen back to the last committed page by
    /// then), and WebKit's message, e.g. "Could not connect to the server.".
    /// Cancellations, including our own policy cancels, are not failures.
    /// The last argument is the number of the navigation that failed
    /// ([`Navigations`]): a failure of a navigation that is no longer the
    /// latest isn't reported at all, and the pane drops one whose number
    /// stopped being current ([`NativeWebView::navigation`]) while it was
    /// queued (a later `load`/`reload`/`back`/`forward`, or a page's own
    /// navigation).
    pub on_failed: Box<dyn Fn(Option<String>, String, u64)>,
    /// Something the user should hear about that is not a load failure; the
    /// page stays as it is. Today only [`DOWNLOAD_UNSUPPORTED`].
    pub on_notice: Box<dyn Fn(String)>,
    /// `target=_blank` or `window.open` asked for an http(s) page. Called
    /// inline, so the request can't be lost to the view being dropped
    /// before a post would run; it must only queue (it can't touch gpui).
    pub on_new_window: Box<dyn Fn(String)>,
    /// The user clicked into the page: gpui's focus should follow (AppKit's
    /// first responder already has), so the tab, not whatever gpui had
    /// focused before, owns the keys.
    pub on_click: Box<dyn Fn()>,
    /// Navigation policy hand-off: http(s) loads in the page; what
    /// [`decide_navigation`] and [`decide_download`] send out (clicked
    /// app-scheme links, clicked main-frame http(s) downloads) goes here.
    /// Called inline (it doesn't touch gpui).
    pub open_external: fn(&str),
}

impl Default for NativeEvents {
    fn default() -> Self {
        Self {
            on_title: Box::new(|_| {}),
            on_url: Box::new(|_| {}),
            on_commit: Box::new(|_, _| {}),
            on_loading: Box::new(|_| {}),
            on_failed: Box::new(|_, _, _| {}),
            on_notice: Box::new(|_| {}),
            on_new_window: Box::new(|_| {}),
            on_click: Box::new(|| {}),
            open_external: link_routing::open_external,
        }
    }
}

/// What to do with a navigation the page asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavDecision {
    /// Let WebKit load it here.
    Load,
    /// Cancel it and hand the URL to the system.
    External,
    /// Cancel it quietly.
    Ignore,
    /// Cancel it and tell the user through `on_notice` (a download we can't
    /// hand over), so the click isn't dead.
    Unsupported,
}

/// How long after a real gesture on a page (see the module docs) a link
/// activation still counts as the user's click. Link activation follows the
/// mouse-up or the key press within a frame or two; a second leaves room for
/// a busy page.
pub(crate) const GESTURE_WINDOW: Duration = Duration::from_secs(1);

/// Whether a navigation of `link_activated` type (`LinkActivated`) is the
/// user's click: one within [`GESTURE_WINDOW`] of the page's last real
/// gesture. WebKit reports a script's `a.click()` as link activation too.
pub(crate) fn user_clicked(link_activated: bool, last_gesture: Option<Instant>, now: Instant) -> bool {
    link_activated && last_gesture.is_some_and(|t| now.saturating_duration_since(t) <= GESTURE_WINDOW)
}

/// Where a navigation comes from, as WebKit reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NavOrigin {
    /// The user clicked a link ([`user_clicked`]: `LinkActivated` right
    /// after a real gesture on the page), as opposed to a script
    /// (`location = …`, `a.click()` with no gesture), a form, a reload or
    /// our own `load`. For a download response, [`response_origin`]: the
    /// user started the navigation that fetched it.
    pub user_initiated: bool,
    /// The frame that started it (`sourceFrame`) is the main frame.
    pub from_main_frame: bool,
}

impl NavOrigin {
    /// Only a click in the top-level page may leave the app.
    fn may_leave_app(self) -> bool {
        self.user_initiated && self.from_main_frame
    }
}

/// Fail-safe navigation policy (Task 5 review ruling):
/// - http(s) loads in the page, as do `about:`, `data:` and `blob:`: the
///   page's own plumbing (the blank tab, iframes, generated content), which
///   must never reach the default browser.
/// - `file:`, `javascript:` and anything we can't classify are ignored,
///   never handed out: `open file:///…/x.app` would launch local files.
/// - Any other scheme (`mailto:`, `tel:`, `vscode:`, `zed:`, `slack:` …)
///   leaves the app only when it passes as a link click in the main frame
///   and the target is the main frame (or a new window). Passing is a
///   heuristic ([`user_clicked`]): a link activation within
///   [`GESTURE_WINDOW`] of a real user gesture on the page, so a script's
///   `a.click()` inside that window passes too. Other script navigations,
///   iframes and navigations with no recent gesture are ignored with a log
///   line, so a page can't launch apps without a real gesture on it. Cost:
///   an "open in app" redirect chain that wasn't started by a click won't
///   launch; the tab's "Open in default browser" button is the way out.
pub(crate) fn decide_navigation(url: &str, to_main_frame: bool, origin: NavOrigin) -> NavDecision {
    match scheme(url).as_deref() {
        Some("http" | "https" | "about" | "data" | "blob") => NavDecision::Load,
        None | Some("file" | "javascript") => {
            log::info!("browser: ignoring a navigation to {}", scheme_label(url));
            NavDecision::Ignore
        }
        Some(_) if to_main_frame && origin.may_leave_app() => NavDecision::External,
        Some(s) => {
            log::info!("browser: not opening {s}: no link click in the main frame");
            NavDecision::Ignore
        }
    }
}

/// A new-window request: http(s) becomes a new tab (`Load`), other schemes
/// follow [`decide_navigation`], and `window.open()` with no URL or
/// `about:blank` (scripts that write into the new window) is ignored: there
/// is no window to give it.
pub(crate) fn decide_new_window(url: &str, origin: NavOrigin) -> NavDecision {
    match decide_navigation(url, true, origin) {
        NavDecision::Load if is_web(url) => NavDecision::Load,
        NavDecision::Load => NavDecision::Ignore,
        other => other,
    }
}

/// Where a download goes. Only the main frame's downloads are handed out, and
/// only those the user asked for: a clicked `<a download>`, or a response
/// whose navigation the user started ([`response_origin`]). The default
/// browser fetches the file again, so only http(s) can go (`External`). Page-generated downloads (`blob:`,
/// `data:`, e.g. "export JSON") exist only inside the page: `Unsupported`.
pub(crate) fn decide_download(url: &str, origin: NavOrigin) -> NavDecision {
    if !origin.from_main_frame {
        log::info!("browser: ignoring a download from a subframe ({})", scheme_label(url));
        NavDecision::Ignore
    } else if !is_web(url) {
        log::info!("browser: downloads from {} aren't supported", scheme_label(url));
        NavDecision::Unsupported
    } else if !origin.user_initiated {
        log::info!("browser: ignoring a download the user didn't click for");
        NavDecision::Ignore
    } else {
        NavDecision::External
    }
}

/// The frame that started a navigation (`sourceFrame`), as far as the
/// download rule cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceFrame {
    /// The page's main frame; also what WebKit reports for the app's own
    /// `loadRequest`, which [`Navigations::began`] tells apart. A nil
    /// source frame counts as this too: a gesture is needed.
    Main,
    /// An iframe, even one whose link targets `_top`.
    Sub,
}

/// Whether a main-frame navigation the page started counts as the user's
/// when its response turns out to be a download (one the app started
/// always does: [`Navigations::began`]): the main frame started it within
/// [`GESTURE_WINDOW`] of a real gesture on the page, whatever its type (a link, a form's submit button, a script
/// answering the click). A script on its own (a timer, page load) never
/// counts, and neither does an iframe: a click in one still stamps the
/// page's gesture, and its `target=_top` link loads the main frame, but
/// [`decide_download`] keeps subframe downloads in.
pub(crate) fn user_started(source: SourceFrame, last_gesture: Option<Instant>, now: Instant) -> bool {
    match source {
        SourceFrame::Main => user_clicked(true, last_gesture, now),
        SourceFrame::Sub => false,
    }
}

/// The origin [`decide_download`] gets for a response WebKit marks as a
/// download. A response has no navigation type; `started` is
/// [`user_started`] for the last main-frame navigation the policy let load
/// (false when there was none), the one that fetched it.
pub(crate) fn response_origin(for_main_frame: bool, started: bool) -> NavOrigin {
    NavOrigin {
        user_initiated: for_main_frame && started,
        from_main_frame: for_main_frame,
    }
}

/// The text `on_notice` gets for an [`NavDecision::Unsupported`] download.
pub(crate) const DOWNLOAD_UNSUPPORTED: &str = "Downloads from this page aren't supported yet";

/// A response WebKit can't show, or one the server marks as an attachment,
/// is a download.
pub(crate) fn is_download(can_show_mime: bool, content_disposition: Option<&str>) -> bool {
    !can_show_mime
        || content_disposition.is_some_and(|d| {
            d.trim_start()
                .get(..10)
                .is_some_and(|p| p.eq_ignore_ascii_case("attachment"))
        })
}

/// Errors that are not load failures: a cancelled load (`stop`, a new
/// navigation, or our own policy cancel), a load interrupted by a policy
/// change (our download hand-off), and a plug-in (media) taking over.
pub(crate) fn is_benign_failure(domain: &str, code: isize) -> bool {
    matches!(
        (domain, code),
        ("NSURLErrorDomain", -999) | ("WebKitErrorDomain", 102 | 204)
    )
}

/// Which main-frame navigation is the view's latest, so a load failure can
/// be matched to the navigation that produced it rather than to whatever
/// is loading when WebKit reports it. Navigations are known by their
/// `WKNavigation`'s address (the view holds the latest one, so no other
/// object can take its address meanwhile); `None` is a nil navigation.
///
/// Each navigation gets a number: the pane's own (`load`, `reload`,
/// `back`, `forward`: [`Self::begin`]) and each new one WebKit starts or
/// commits, page-initiated ones included ([`Self::started`]). A failure is
/// tagged with its navigation's number only if that navigation is still
/// the latest ([`Self::failure`]); the pane shows it only if the number is
/// still current when the event arrives (`failure_is_current` in
/// `mod.rs`), so one queued before a later navigation began is dropped.
///
/// Nil (assumed, not observed: WebKit documents the parameter as
/// nullable): a nil start is a new navigation of unknown identity, and a
/// nil failure belongs only to such a navigation.
#[derive(Debug, Default)]
pub(crate) struct Navigations {
    number: u64,
    /// The latest navigation and its number; `None` after the pane began
    /// one WebKit gave no `WKNavigation` for (nothing is current yet).
    latest: Option<(Option<usize>, u64)>,
    /// The latest navigation is one the pane began ([`Self::began`]).
    pane_began: bool,
}

impl Navigations {
    /// The number of the latest navigation.
    pub(crate) fn current(&self) -> u64 {
        self.number
    }

    /// The pane started a navigation; `id` is the `WKNavigation` WebKit
    /// returned for it, if any. Anything earlier stops being current.
    pub(crate) fn begin(&mut self, id: Option<usize>) {
        self.number = self.number.wrapping_add(1);
        self.latest = id.map(|id| (Some(id), self.number));
        self.pane_began = id.is_some();
    }

    /// Whether the latest navigation is one the pane began (the app's
    /// `load`, `reload`, `back`, `forward`), not the page: a download its
    /// response turns out to be was asked for. It stays so through a
    /// server redirect, which keeps the `WKNavigation`.
    pub(crate) fn began(&self) -> bool {
        self.pane_began
    }

    /// WebKit started (or committed) a main-frame navigation. A new one,
    /// including a page's own, becomes the latest; the latest reported
    /// again changes nothing. Returns whether it was new.
    pub(crate) fn started(&mut self, id: Option<usize>) -> bool {
        if id.is_some() && self.latest.is_some_and(|(latest, _)| latest == id) {
            return false;
        }
        self.number = self.number.wrapping_add(1);
        self.latest = Some((id, self.number));
        self.pane_began = false;
        true
    }

    /// The number to tag a failure of navigation `id` with, or `None` when
    /// it isn't the latest navigation (a later one has begun): drop it.
    pub(crate) fn failure(&self, id: Option<usize>) -> Option<u64> {
        self.latest
            .filter(|&(latest, _)| latest == id)
            .map(|(_, number)| number)
    }
}

/// gpui's top-left `y` for a rect of `height` → the bottom-left `y` an
/// unflipped NSView of `parent_height` uses.
pub(crate) fn flip_y(bounds_y: f32, height: f32, parent_height: f32) -> f32 {
    parent_height - bounds_y - height
}

/// A rect where gpui's drawing shows through the page and takes the
/// pointer: the conductor's bubble or badge (cut away whole), or his
/// figure's rect (cut along his outline, see [`SpriteMask`]).
/// In gpui window coordinates (logical points, top-left origin) as
/// [`set_punch_through`] takes them; [`holes_in_page`] makes them
/// page-local. `radius` rounds the corners, as the element draws them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Hole {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
}

impl Hole {
    pub(crate) fn from_bounds(bounds: gpui::Bounds<gpui::Pixels>, radius: f32) -> Self {
        Self {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            w: f32::from(bounds.size.width),
            h: f32::from(bounds.size.height),
            radius,
        }
    }
}

/// What cuts holes in a window's pages ([`HoleSources`]), in the order
/// their holes go into the mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum HoleSource {
    /// The conductor's bubble or badge (his figure goes as a [`Sprite`]).
    Conductor,
    /// A tooltip gpui draws over the browser toolbar and the page under it.
    Tooltip,
}

/// One window's holes, by the source that reported them: each source
/// replaces or clears only its own ([`HoleSources::set`]), so the
/// conductor's report every frame leaves a tooltip's hole alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct HoleSources(Vec<(HoleSource, Vec<Hole>)>);

impl HoleSources {
    /// `source`'s holes are now `holes` (none clears them). Whether that
    /// changed anything.
    pub(crate) fn set(&mut self, source: HoleSource, holes: Vec<Hole>) -> bool {
        let at = self.0.binary_search_by_key(&source, |(s, _)| *s);
        match (at, holes.is_empty()) {
            (Ok(i), _) if self.0[i].1 == holes => false,
            (Err(_), true) => false,
            (Ok(i), true) => {
                self.0.remove(i);
                true
            }
            (Ok(i), false) => {
                self.0[i].1 = holes;
                true
            }
            (Err(i), false) => {
                self.0.insert(i, (source, holes));
                true
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Every hole to cut, the conductor's first. The mask's even-odd rule
    /// would cancel two holes where they overlap, so a tooltip's is cut
    /// clear of his holes and of `figure` (his sprite's layer rect,
    /// [`sprite_layer_rect`]) into square pieces ([`clear_of`]); away
    /// from him, it is untouched.
    pub(crate) fn combined(&self, figure: Option<Hole>) -> Vec<Hole> {
        let his: Vec<Hole> = self
            .0
            .iter()
            .filter(|(s, _)| *s == HoleSource::Conductor)
            .flat_map(|(_, holes)| holes.iter().copied())
            .chain(figure)
            .collect();
        self.0
            .iter()
            .flat_map(|(source, holes)| match source {
                HoleSource::Conductor => holes.clone(),
                HoleSource::Tooltip => holes.iter().flat_map(|h| clear_of(*h, &his)).collect(),
            })
            .collect()
    }
}

/// `hole` less every rect in `cuts` (taken as their bounding rects): the
/// pieces left, square-cornered once cut, none overlapping another; `hole`
/// itself when nothing touches it.
fn clear_of(hole: Hole, cuts: &[Hole]) -> Vec<Hole> {
    cuts.iter().fold(vec![hole], |pieces, cut| {
        pieces.into_iter().flat_map(|p| subtract(p, cut)).collect()
    })
}

/// `hole` less `cut`: up to four pieces (above, below, then left and right
/// of the overlap), or `hole` itself when they don't overlap.
fn subtract(hole: Hole, cut: &Hole) -> Vec<Hole> {
    let (left, top) = (hole.x.max(cut.x), hole.y.max(cut.y));
    let right = (hole.x + hole.w).min(cut.x + cut.w);
    let bottom = (hole.y + hole.h).min(cut.y + cut.h);
    if left >= right || top >= bottom {
        return vec![hole];
    }
    let piece = |x: f32, y: f32, w: f32, h: f32| Hole { x, y, w, h, radius: 0.0 };
    [
        piece(hole.x, hole.y, hole.w, top - hole.y),
        piece(hole.x, bottom, hole.w, hole.y + hole.h - bottom),
        piece(hole.x, top, left - hole.x, bottom - top),
        piece(right, top, hole.x + hole.w - right, bottom - top),
    ]
    .into_iter()
    .filter(|p| p.w > 0.0 && p.h > 0.0)
    .collect()
}

/// The window's `holes` that touch a page placed at `page` (x, y, width,
/// height, in the same window coordinates `set_frame` takes), moved into
/// the page's own top-left coordinates. Holes that miss the page or have
/// no area are dropped, so a conductor off the page means no mask at all.
/// Corner radii are clamped to half the shorter side (CoreGraphics refuses
/// more). Holes are not clipped to the page: the mask's even-odd fill only
/// matters inside it.
pub(crate) fn holes_in_page(holes: &[Hole], page: (f32, f32, f32, f32)) -> Vec<Hole> {
    let (px, py, pw, ph) = page;
    holes
        .iter()
        .map(|h| Hole {
            x: h.x - px,
            y: h.y - py,
            radius: h.radius.min(h.w / 2.0).min(h.h / 2.0).max(0.0),
            ..*h
        })
        .filter(|h| h.w > 0.0 && h.h > 0.0 && h.x < pw && h.x + h.w > 0.0 && h.y < ph && h.y + h.h > 0.0)
        .collect()
}

/// Whether the page-local point (`x`, `y`, top-left origin) falls in one
/// of the page-local `holes`, rounded corners included: the container's
/// `hitTest:` answers nil there, so the click goes to gpui.
pub(crate) fn in_any_hole(holes: &[Hole], x: f32, y: f32) -> bool {
    holes.iter().any(|h| {
        if x < h.x || x >= h.x + h.w || y < h.y || y >= h.y + h.h {
            return false;
        }
        // Inside the rect; in a corner square, it must be inside the arc.
        let r = h.radius.min(h.w / 2.0).min(h.h / 2.0).max(0.0);
        let cx = x.clamp(h.x + r, h.x + h.w - r);
        let cy = y.clamp(h.y + r, h.y + h.h - r);
        (x - cx).powi(2) + (y - cy).powi(2) <= r * r
    })
}

/// The conductor's current sprite frame where gpui draws it: `frame` names
/// the picture (gpui's `ImageId`, never reused, so an accent change that
/// re-renders his frames is a new picture), `rect` the drawn rect, which
/// is his figure's (a square frame in a square box: `ObjectFit::Contain`
/// fills it exactly). In window coordinates as reported, page-local once
/// [`sprite_in_page`] has placed it. He is never drawn mirrored or
/// flipped (his bubble changes sides, he doesn't), so there is no
/// orientation to carry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpriteMask {
    pub frame: usize,
    pub rect: Hole,
}

/// The conductor's figure as [`set_punch_through`] gets it each frame: the
/// picture gpui draws there and its laid-out rect (window coordinates).
/// Cheap to report every frame (an `Arc` and a rect); two are the same
/// when their picture id and rect are, so a resting, unanimated conductor
/// costs a comparison and no image work.
#[derive(Clone, Debug)]
pub(crate) struct Sprite {
    pub image: std::sync::Arc<gpui::RenderImage>,
    pub rect: Hole,
}

impl PartialEq for Sprite {
    fn eq(&self, other: &Self) -> bool {
        self.image.id == other.image.id && self.rect == other.rect
    }
}

impl Sprite {
    pub(crate) fn mask(&self) -> SpriteMask {
        SpriteMask { frame: self.image.id.0, rect: self.rect }
    }
}

/// What a page's mask cuts: its size, its page-local holes (cut whole) and
/// the conductor's sprite (cut where his picture is opaque). `None` is no
/// mask.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PageMask {
    pub width: f32,
    pub height: f32,
    pub holes: Vec<Hole>,
    pub sprite: Option<SpriteMask>,
}

impl PageMask {
    /// Whether a page-local point goes to gpui: in a hole, or anywhere in
    /// his sprite's rect, transparent pixels included, so he is as easy to
    /// grab as before.
    pub(crate) fn hit(&self, x: f32, y: f32) -> bool {
        in_any_hole(&self.holes, x, y) || self.sprite.is_some_and(|s| in_any_hole(&[s.rect], x, y))
    }
}

/// The mask for a page of `width` × `height` with page-local `holes` and
/// `sprite`.
pub(crate) fn page_mask(
    holes: Vec<Hole>,
    sprite: Option<SpriteMask>,
    width: f32,
    height: f32,
) -> Option<PageMask> {
    (!holes.is_empty() || sprite.is_some()).then_some(PageMask { width, height, holes, sprite })
}

/// Whether the applied mask's shape must be redone for `next`: a hole or
/// the sprite's rect appeared, went or moved, or the page changed size
/// (the mask's outer rect is the page's bounds). A new sprite frame alone
/// is not a shape change ([`mask_frame_changed`]). Sub-hundredth-of-a-point
/// float noise is no change, so a resting conductor never touches the
/// layer.
pub(crate) fn mask_changed(applied: Option<&PageMask>, next: Option<&PageMask>) -> bool {
    const EPSILON: f32 = 0.01;
    let near = |a: f32, b: f32| (a - b).abs() < EPSILON;
    let same = |p: &Hole, q: &Hole| {
        near(p.x, q.x) && near(p.y, q.y) && near(p.w, q.w) && near(p.h, q.h) && near(p.radius, q.radius)
    };
    match (applied, next) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            !(near(a.width, b.width)
                && near(a.height, b.height)
                && a.holes.len() == b.holes.len()
                && a.holes.iter().zip(&b.holes).all(|(p, q)| same(p, q))
                && match (&a.sprite, &b.sprite) {
                    (None, None) => true,
                    (Some(p), Some(q)) => same(&p.rect, &q.rect),
                    _ => false,
                })
        }
        _ => true,
    }
}

/// Whether the sprite's picture differs between the applied mask and
/// `next`, so the mask image must be swapped (its rect may be the same).
pub(crate) fn mask_frame_changed(applied: Option<&PageMask>, next: Option<&PageMask>) -> bool {
    let frame = |m: Option<&PageMask>| m.and_then(|m| m.sprite).map(|s| s.frame);
    frame(applied) != frame(next)
}

/// gpui draws an image on device pixels: each edge of its bounds is rounded
/// (half toward zero) to the device grid (`Window::snap_bounds`). The
/// sprite's mask is put where gpui puts the sprite, so `rect` (logical
/// points) gets the same rounding at `scale` device pixels per point.
pub(crate) fn snap_to_device(rect: Hole, scale: f32) -> Hole {
    let snap = |v: f32| ((v * scale).abs() - 0.5).ceil().copysign(v) / scale;
    let (left, top) = (snap(rect.x), snap(rect.y));
    let right = snap(rect.x + rect.w).max(left);
    let bottom = snap(rect.y + rect.h).max(top);
    Hole { x: left, y: top, w: right - left, h: bottom - top, ..rect }
}

/// `sprite` (window coordinates) moved into the page placed at `page`, as
/// [`holes_in_page`] moves holes; `None` when he isn't over the page.
pub(crate) fn sprite_in_page(sprite: SpriteMask, page: (f32, f32, f32, f32)) -> Option<SpriteMask> {
    let rect = holes_in_page(&[sprite.rect], page).pop()?;
    Some(SpriteMask { rect, ..sprite })
}

/// Pixels of "page shows" around the mask image, so its layer overhangs the
/// sprite's rect. The rect itself is a whole hole in the shape mask and the
/// image layer fills it back in; with both edges on the same fractional
/// line their anti-aliasing would leave a faint seam (a probe measured 75%
/// page there). Overhanging, the hole's edge falls inside the image (fully
/// "page" in the padding) and the image's edge on solid shape: no seam.
pub(crate) const SPRITE_PAD_PX: usize = 2;

/// Where the mask image's layer goes: `rect` grown by [`SPRITE_PAD_PX`] of a
/// `frame_w` × `frame_h` picture drawn into it, so the padded image lines
/// up pixel for pixel with the sprite (1pt for his 176px frame in 88pt).
/// That is less than the 2pt between him and his bubble or badge, whose
/// holes it must not reach.
pub(crate) fn sprite_layer_rect(rect: Hole, frame_w: usize, frame_h: usize) -> Hole {
    let pad = SPRITE_PAD_PX as f32;
    let dx = pad * rect.w / frame_w as f32;
    let dy = pad * rect.h / frame_h as f32;
    Hole { x: rect.x - dx, y: rect.y - dy, w: rect.w + 2.0 * dx, h: rect.h + 2.0 * dy, ..rect }
}

/// The mask image for a sprite frame: `width` × `height` pixels with alpha
/// as the 4th byte of each (gpui's BGRA; straight or premultiplied makes no
/// difference, alpha is the same byte either way), turned into the alpha
/// that keeps the page: `255 - alpha`, so the page shows where he is
/// transparent and is cut where he is opaque. Gray + alpha, 2 bytes a
/// pixel, premultiplied (CoreGraphics' only form for gray with alpha):
/// both bytes are that alpha, white at it. Padded on every side by
/// [`SPRITE_PAD_PX`] of 255 (the page shows), so the result is
/// `width + 2·pad` × `height + 2·pad`, top row first like the input.
/// `None` if `bgra` isn't `width × height × 4` bytes, or has no pixels.
pub(crate) fn inverted_alpha(bgra: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || bgra.len() != width * height * 4 {
        return None;
    }
    let pad = SPRITE_PAD_PX;
    let out_w = width + 2 * pad;
    let mut out = vec![255u8; out_w * (height + 2 * pad) * 2];
    for (y, row) in bgra.chunks_exact(width * 4).enumerate() {
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            let keep = 255 - px[3];
            let at = ((y + pad) * out_w + x + pad) * 2;
            out[at] = keep;
            out[at + 1] = keep;
        }
    }
    Some(out)
}

/// Safari's version when it can't be read from Safari.app (Safari 26
/// shipped with macOS 26, the fall 2025 release). Only the fallback; the
/// installed Safari's own version is preferred.
pub(crate) const SAFARI_FALLBACK_VERSION: &str = "26.0";

/// What WebKit appends to its user agent so sites see Safari:
/// `Version/<major.minor> Safari/605.1.15`, the token Safari itself sends.
/// WKWebView's default agent stops at "(KHTML, like Gecko)", and sites such
/// as Google then serve their legacy page. Only the suffix is set, never a
/// full custom agent, so WebKit keeps its own platform and engine parts.
/// `version` is Safari.app's `CFBundleShortVersionString`.
pub(crate) fn safari_app_name(version: Option<&str>) -> String {
    let major_minor = version
        .map(|v| v.split('.').take(2).collect::<Vec<_>>().join("."))
        .filter(|v| {
            !v.is_empty()
                && v.split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        });
    format!(
        "Version/{} Safari/605.1.15",
        major_minor.as_deref().unwrap_or(SAFARI_FALLBACK_VERSION)
    )
}

fn scheme(url: &str) -> Option<String> {
    url::Url::parse(url).ok().map(|u| u.scheme().to_owned())
}

fn is_web(url: &str) -> bool {
    matches!(scheme(url).as_deref(), Some("http" | "https"))
}

/// The scheme alone, for log lines: never the URL, whose query may carry
/// tokens.
fn scheme_label(url: &str) -> String {
    scheme(url).map_or_else(|| "an unparsable URL".to_string(), |s| format!("{s}:"))
}

#[cfg(target_os = "macos")]
pub(crate) use mac::{
    NativeWebView, inspector_available, set_punch_through, set_tooltip_hole,
    window_is_minimized_or_hidden,
};

#[cfg(windows)]
pub(crate) use win::{
    NativeWebView, inspector_available, set_punch_through, set_tooltip_hole,
    window_is_minimized_or_hidden,
};

/// Edge WebView2 in a child window of gpui's (see the file's docs).
#[cfg(windows)]
#[path = "webview_win.rs"]
mod win;

#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) use other::{
    NativeWebView, inspector_available, set_punch_through, set_tooltip_hole,
    window_is_minimized_or_hidden,
};

/// No native web view on Linux yet. `NativeWebView::new` always fails, so
/// the pane shows its load-failure state; the type is uninhabited, so none
/// of its methods can ever run.
#[cfg(not(any(target_os = "macos", windows)))]
mod other {
    use super::{Hole, InspectorMove, InspectorPlace, NativeEvents, Sprite};
    use gpui::{Bounds, Pixels, Window};

    pub(crate) fn inspector_available() -> bool {
        false
    }
    pub(crate) fn set_punch_through(_: &Window, _: Vec<Hole>, _: Option<Sprite>) {}
    pub(crate) fn set_tooltip_hole(_: &Window, _: Option<Hole>) {}
    pub(crate) fn window_is_minimized_or_hidden(_: &Window) -> bool {
        false
    }

    pub(crate) struct NativeWebView(std::convert::Infallible);

    impl NativeWebView {
        pub(crate) fn new(_: &Window, _: &str, _: NativeEvents) -> anyhow::Result<Self> {
            anyhow::bail!("browser tabs need macOS WebKit; not available on this platform yet")
        }
        pub(crate) fn set_frame(&self, _: Bounds<Pixels>, _: &Window) {
            match self.0 {}
        }
        pub(crate) fn set_visible(&self, _: bool) {
            match self.0 {}
        }
        pub(crate) fn hide(&self) -> bool {
            match self.0 {}
        }
        pub(crate) fn set_pane_focused(&self, _: bool) {
            match self.0 {}
        }
        pub(crate) fn release_focus(&self) -> bool {
            match self.0 {}
        }
        pub(crate) fn navigation(&self) -> u64 {
            match self.0 {}
        }
        pub(crate) fn load(&self, _: &str) {
            match self.0 {}
        }
        pub(crate) fn back(&self) {
            match self.0 {}
        }
        pub(crate) fn forward(&self) {
            match self.0 {}
        }
        pub(crate) fn reload(&self) {
            match self.0 {}
        }
        pub(crate) fn stop(&self) {
            match self.0 {}
        }
        pub(crate) fn focus(&self) {
            match self.0 {}
        }
        pub(crate) fn can_go_back(&self) -> bool {
            match self.0 {}
        }
        pub(crate) fn can_go_forward(&self) -> bool {
            match self.0 {}
        }
        pub(crate) fn inspector_visible(&self) -> bool {
            match self.0 {}
        }
        pub(crate) fn toggle_inspector(&self) -> bool {
            match self.0 {}
        }
        pub(crate) fn inspector_place(&self) -> InspectorPlace {
            match self.0 {}
        }
        pub(crate) fn inspector_has_focus(&self) -> bool {
            match self.0 {}
        }
        pub(crate) fn move_inspector(&self, _: InspectorMove) {
            match self.0 {}
        }
        pub(crate) fn recover_focus(&self) {
            match self.0 {}
        }
    }
}

/// WKWebView in a child view of gpui's (see the file's docs).
#[cfg(target_os = "macos")]
#[path = "webview_mac.rs"]
mod mac;

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[test]
    #[cfg(debug_assertions)]
    fn native_events_build_and_flip_y() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        let events = NativeEvents {
            on_title: Box::new(move |t| log.borrow_mut().push(format!("title {t}"))),
            ..NativeEvents::default()
        };
        (events.on_title)("Home".into());
        (events.on_url)("http://localhost:3000/".into());
        (events.on_loading)(true);
        (events.on_failed)(None, "Could not connect to the server.".into(), 0);
        (events.on_notice)(DOWNLOAD_UNSUPPORTED.into());
        (events.on_new_window)("http://localhost:3000/new".into());
        assert_eq!(*seen.borrow(), ["title Home"]);

        // A 100pt-tall rect at the top of an 800pt view sits at y=700 in
        // AppKit's bottom-left coordinates.
        assert_eq!(flip_y(0.0, 100.0, 800.0), 700.0);
        // ...and one flush with the bottom sits at y=0.
        assert_eq!(flip_y(700.0, 100.0, 800.0), 0.0);
        // A tab body below a 40pt strip, 20pt above the window bottom.
        assert_eq!(flip_y(40.0, 540.5, 600.5), 20.0);
    }

    /// A link the user clicked in the top-level page.
    const CLICK: NavOrigin = NavOrigin { user_initiated: true, from_main_frame: true };
    /// `location = …` / a redirect / our own load, from the top-level page.
    const SCRIPT: NavOrigin = NavOrigin { user_initiated: false, from_main_frame: true };
    /// A link the user clicked inside an iframe (even one targeting `_top`).
    const SUBFRAME_CLICK: NavOrigin = NavOrigin { user_initiated: true, from_main_frame: false };

    #[test]
    fn web_schemes_load_in_the_page() {
        for u in [
            "http://localhost:3000/",
            "https://example.com/x",
            "about:blank",
            "about:srcdoc",
            "data:text/html,hi",
            "blob:http://localhost:3000/1f2e",
        ] {
            for origin in [CLICK, SCRIPT, SUBFRAME_CLICK] {
                assert_eq!(decide_navigation(u, true, origin), NavDecision::Load, "{u}");
                assert_eq!(decide_navigation(u, false, origin), NavDecision::Load, "{u}");
            }
        }
    }

    #[test]
    fn app_schemes_leave_only_on_a_main_frame_click() {
        for u in ["mailto:a@b.c", "zed://file/x", "vscode://x", "slack://open", "tel:123"] {
            assert_eq!(decide_navigation(u, true, CLICK), NavDecision::External, "{u}");
            // Script `location = …` or a redirect the user didn't click.
            assert_eq!(decide_navigation(u, true, SCRIPT), NavDecision::Ignore, "{u}");
            // A click inside an iframe, including one that navigates `top`.
            assert_eq!(decide_navigation(u, true, SUBFRAME_CLICK), NavDecision::Ignore, "{u}");
            // A main-frame click that targets a subframe.
            assert_eq!(decide_navigation(u, false, CLICK), NavDecision::Ignore, "{u}");
        }
    }

    #[test]
    fn file_javascript_and_unknown_never_leave() {
        for u in ["file:///etc/hosts", "file:///Applications/Calc.app", "javascript:alert(1)", ""] {
            for origin in [CLICK, SCRIPT, SUBFRAME_CLICK] {
                assert_eq!(decide_navigation(u, true, origin), NavDecision::Ignore, "{u}");
            }
        }
    }

    #[test]
    fn new_windows_open_web_pages_only() {
        assert_eq!(decide_new_window("http://localhost:3000/a", CLICK), NavDecision::Load);
        // window.open() from script still gets a tab: a click handler's
        // window.open isn't `LinkActivated`. What keeps a script from opening
        // windows with no gesture is WebKit, with
        // `javaScriptCanOpenWindowsAutomatically` off (`NativeWebView::new`),
        // plus the pane's one-tab-per-second limit (`new_window_allowed`).
        assert_eq!(decide_new_window("https://example.com", SCRIPT), NavDecision::Load);
        assert_eq!(decide_new_window("mailto:a@b.c", CLICK), NavDecision::External);
        assert_eq!(decide_new_window("mailto:a@b.c", SCRIPT), NavDecision::Ignore);
        assert_eq!(decide_new_window("mailto:a@b.c", SUBFRAME_CLICK), NavDecision::Ignore);
        assert_eq!(decide_new_window("file:///etc/hosts", CLICK), NavDecision::Ignore);
        assert_eq!(decide_new_window("", CLICK), NavDecision::Ignore);
        assert_eq!(decide_new_window("about:blank", CLICK), NavDecision::Ignore);
        assert_eq!(decide_new_window("data:text/html,hi", CLICK), NavDecision::Ignore);
    }

    #[test]
    fn only_clicked_main_frame_web_downloads_leave_the_app() {
        assert_eq!(decide_download("https://example.com/a.zip", CLICK), NavDecision::External);
        assert_eq!(decide_download("http://localhost:3000/dl", CLICK), NavDecision::External);
        // Subframe downloads (hidden iframes, attachment responses) stay in.
        assert_eq!(decide_download("https://example.com/a.zip", SUBFRAME_CLICK), NavDecision::Ignore);
        assert_eq!(decide_download("blob:http://localhost:3000/1f2e", SUBFRAME_CLICK), NavDecision::Ignore);
        // A script-started download in the main frame.
        assert_eq!(decide_download("https://example.com/a.zip", SCRIPT), NavDecision::Ignore);
        // Page-generated: nothing outside the page can fetch these; tell the user.
        assert_eq!(decide_download("blob:http://localhost:3000/1f2e", CLICK), NavDecision::Unsupported);
        assert_eq!(decide_download("data:application/json,{}", CLICK), NavDecision::Unsupported);
        assert_eq!(decide_download("file:///etc/hosts", CLICK), NavDecision::Unsupported);
        assert_eq!(decide_download("", CLICK), NavDecision::Unsupported);
    }

    #[test]
    fn a_download_response_goes_only_if_the_user_started_its_navigation() {
        let t0 = Instant::now();
        let url = "https://example.com/report.csv";
        // A link, a form's button, or a script answering the click.
        assert!(user_started(SourceFrame::Main, Some(t0), t0 + Duration::from_millis(300)));
        // A script on its own: no gesture, or one long before.
        assert!(!user_started(SourceFrame::Main, None, t0));
        assert!(!user_started(SourceFrame::Main, Some(t0), t0 + GESTURE_WINDOW + Duration::from_millis(1)));

        let started = response_origin(true, true);
        assert_eq!(decide_download(url, started), NavDecision::External);
        // A script's `location = "/report.csv"` with no gesture.
        assert_eq!(decide_download(url, response_origin(true, false)), NavDecision::Ignore);
        // A subframe's attachment, even after a click.
        assert_eq!(decide_download(url, response_origin(false, true)), NavDecision::Ignore);
        assert!(!response_origin(false, true).user_initiated);
    }

    #[test]
    fn an_iframes_top_link_cannot_start_a_download() {
        let t0 = Instant::now();
        let url = "https://example.com/report.csv";
        let response_for = |source| {
            let started = user_started(source, Some(t0), t0 + Duration::from_millis(100));
            // Its response arrives for the main frame (`target=_top`).
            decide_download(url, response_origin(true, started))
        };
        // Clicked in an iframe, right after a real gesture on the page.
        assert_eq!(response_for(SourceFrame::Sub), NavDecision::Ignore);
        // The same click in the main frame still goes.
        assert_eq!(response_for(SourceFrame::Main), NavDecision::External);
    }

    #[test]
    fn a_link_activation_is_a_click_only_right_after_a_real_gesture() {
        let t0 = Instant::now();
        // A real click or Return on a focused link, then WebKit's activation.
        assert!(user_clicked(true, Some(t0), t0));
        assert!(user_clicked(true, Some(t0), t0 + Duration::from_millis(300)));
        assert!(user_clicked(true, Some(t0), t0 + GESTURE_WINDOW));
        // A script's `a.click()` with no gesture, or long after the last one.
        assert!(!user_clicked(true, None, t0));
        assert!(!user_clicked(true, Some(t0), t0 + GESTURE_WINDOW + Duration::from_millis(1)));
        // Not a link activation (a script's `location = …`, a reload), even
        // right after a click.
        assert!(!user_clicked(false, Some(t0), t0));
        // A clock that reads earlier than the gesture never panics.
        assert!(user_clicked(true, Some(t0 + Duration::from_millis(5)), t0));
    }

    #[test]
    fn downloads_are_unshowable_or_attachments() {
        assert!(is_download(false, None));
        assert!(is_download(true, Some("attachment; filename=\"a.zip\"")));
        assert!(is_download(true, Some(" Attachment")));
        assert!(!is_download(true, None));
        assert!(!is_download(true, Some("inline")));
        assert!(!is_download(true, Some("attach")));
    }

    #[test]
    fn user_agent_names_safari_like_safari_does() {
        assert_eq!(safari_app_name(Some("27.3")), "Version/27.3 Safari/605.1.15");
        // Safari's own token carries major.minor only.
        assert_eq!(safari_app_name(Some("18.6.1")), "Version/18.6 Safari/605.1.15");
        assert_eq!(safari_app_name(Some("26")), "Version/26 Safari/605.1.15");
        // No Safari, or a version we can't read: the fallback.
        let fallback = format!("Version/{SAFARI_FALLBACK_VERSION} Safari/605.1.15");
        assert_eq!(safari_app_name(None), fallback);
        assert_eq!(safari_app_name(Some("")), fallback);
        assert_eq!(safari_app_name(Some("beta 3")), fallback);
    }

    #[test]
    fn key_events_name_keys_the_way_the_catalog_does() {
        // US layout, ⌘ applied: the character on the key.
        assert_eq!(chord_key("t", 17).as_deref(), Some("t"));
        assert_eq!(chord_key("T", 17).as_deref(), Some("t"));
        assert_eq!(chord_key("]", 30).as_deref(), Some("]"));
        assert_eq!(chord_key(",", 43).as_deref(), Some(","));
        assert_eq!(chord_key("1", 18).as_deref(), Some("1"));
        assert_eq!(chord_key("\u{f701}", 125).as_deref(), Some("down"));
        assert_eq!(chord_key("\u{f700}", 126).as_deref(), Some("up"));
        assert_eq!(chord_key("\u{f702}", 123).as_deref(), Some("left"));
        assert_eq!(chord_key("\r", 36).as_deref(), Some("enter"));
        // A layout with no ASCII on the key (Russian ⌘е): the US key.
        assert_eq!(chord_key("е", 17).as_deref(), Some("t"));
        assert_eq!(chord_key("х", 33).as_deref(), Some("["));
        assert_eq!(chord_key("", 13).as_deref(), Some("w"));
        // Neither: unknown, so not an app shortcut.
        assert_eq!(chord_key("é", 200), None);
    }

    #[test]
    fn shifted_punctuation_matches_both_ways_a_chord_is_written() {
        use crate::shortcuts::{Chord, is_app_shortcut};
        // ⌘⇧] on a US layout: "]" with ⌘ alone, "}" with ⌘⇧.
        let pressed = event_chords("]", "}", 30, true, true, false, false);
        // The catalog writes it `cmd-shift-]`; a chord rebound by pressing
        // it is stored the way gpui reads keys, `cmd-}`.
        for stored in ["cmd-shift-]", "cmd-}"] {
            let app = [Chord::parse(stored).unwrap()];
            assert!(pressed.iter().any(|c| is_app_shortcut(c, &app)), "{stored}");
        }
        // ⌘⇧7 rebound by pressing it is stored as `cmd-&`.
        let app = [Chord::parse("cmd-&").unwrap()];
        let pressed = event_chords("7", "&", 26, true, true, false, false);
        assert!(pressed.iter().any(|c| is_app_shortcut(c, &app)));
        // Letters keep shift in both namings: one chord, ⌘⇧Z is still redo.
        let pressed = event_chords("z", "Z", 6, true, true, false, false);
        assert_eq!(pressed, [Chord::new("z", true, true, false, false)]);
        // No shift, one chord.
        assert_eq!(event_chords("t", "T", 17, true, false, false, false).len(), 1);
    }

    #[test]
    fn only_a_focused_pages_own_chords_go_to_the_page() {
        // (page_has_keyboard, page_has_gpui_focus, command, app_chord) -> route.
        // The second input is false with gpui's focus in the tab's address
        // bar as well as outside the tab (`gpui_focus_on_page` in mod.rs).
        use KeyRoute::{AsUsual, Page};
        let table = [
            ((false, false, false, false), AsUsual),
            ((false, false, false, true), AsUsual),
            ((false, false, true, false), AsUsual),
            ((false, false, true, true), AsUsual),
            ((false, true, false, false), AsUsual),
            ((false, true, false, true), AsUsual),
            ((false, true, true, false), AsUsual),
            ((false, true, true, true), AsUsual),
            ((true, false, false, false), AsUsual),
            ((true, false, false, true), AsUsual),
            // The page kept AppKit's first responder after gpui's focus left
            // the tab (⌘⇧F into the tools panel) or moved to the address bar
            // (a click on it): the panel or the address bar gets its keys.
            ((true, false, true, false), AsUsual),
            ((true, false, true, true), AsUsual),
            // Typing without ⌘ never passes through the monitor's routing.
            ((true, true, false, false), AsUsual),
            ((true, true, false, true), AsUsual),
            ((true, true, true, false), Page),
            // An app chord reaches gpui even over a focused page.
            ((true, true, true, true), AsUsual),
        ];
        for ((page, pane, command, app), route) in table {
            assert_eq!(
                route_key(page, pane, command, app),
                route,
                "page={page} pane={pane} command={command} app={app}"
            );
        }
    }

    fn hole(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Hole {
        Hole { x, y, w, h, radius }
    }

    #[test]
    fn each_source_sets_and_clears_only_its_own_holes() {
        let bubble = hole(500.0, 400.0, 200.0, 60.0, 8.0);
        let tip = hole(10.0, 20.0, 60.0, 20.0, 6.0);
        let mut sources = HoleSources::default();
        assert!(sources.is_empty());
        // Nothing to clear: no change.
        assert!(!sources.set(HoleSource::Tooltip, Vec::new()));
        // The tooltip reports first; the conductor's holes still come first.
        assert!(sources.set(HoleSource::Tooltip, vec![tip]));
        assert!(sources.set(HoleSource::Conductor, vec![bubble]));
        assert_eq!(sources.combined(None), vec![bubble, tip]);
        // The same report again costs nothing.
        assert!(!sources.set(HoleSource::Tooltip, vec![tip]));
        // No conductor (his empty report) leaves the tooltip's hole alone…
        assert!(sources.set(HoleSource::Conductor, Vec::new()));
        assert_eq!(sources.combined(None), vec![tip]);
        assert!(!sources.is_empty());
        // …and the tooltip hiding clears only its own.
        assert!(sources.set(HoleSource::Conductor, vec![bubble]));
        assert!(sources.set(HoleSource::Tooltip, Vec::new()));
        assert_eq!(sources.combined(None), vec![bubble]);
        assert!(sources.set(HoleSource::Conductor, Vec::new()));
        assert!(sources.is_empty());
    }

    #[test]
    fn a_tooltip_hole_never_overlaps_the_conductor_s() {
        // Even-odd: two holes that overlapped would cancel where they met.
        let tip = hole(100.0, 20.0, 80.0, 20.0, 6.0);
        let mut sources = HoleSources::default();
        sources.set(HoleSource::Tooltip, vec![tip]);
        // Clear of him: untouched, corners and all.
        sources.set(HoleSource::Conductor, vec![hole(300.0, 300.0, 50.0, 50.0, 8.0)]);
        assert_eq!(sources.combined(Some(hole(400.0, 400.0, 90.0, 90.0, 0.0)))[1..], [tip]);
        // His bubble over its right end: the tooltip keeps its left part.
        let bubble = hole(160.0, 0.0, 100.0, 30.0, 8.0);
        sources.set(HoleSource::Conductor, vec![bubble]);
        assert_eq!(
            sources.combined(None),
            vec![bubble, hole(100.0, 30.0, 80.0, 10.0, 0.0), hole(100.0, 20.0, 60.0, 10.0, 0.0)]
        );
        // His figure (the sprite's padded layer rect) over its middle.
        sources.set(HoleSource::Conductor, Vec::new());
        let figure = hole(130.0, 10.0, 20.0, 20.0, 0.0);
        let cut = sources.combined(Some(figure));
        assert_eq!(
            cut,
            vec![
                hole(100.0, 30.0, 80.0, 10.0, 0.0),
                hole(100.0, 20.0, 30.0, 10.0, 0.0),
                hole(150.0, 20.0, 30.0, 10.0, 0.0),
            ]
        );
        // Under him entirely: no tooltip hole at all.
        assert_eq!(sources.combined(Some(hole(90.0, 10.0, 100.0, 40.0, 0.0))), vec![]);
        // Whatever the cut, no piece overlaps him or another piece.
        let overlaps = |a: &Hole, b: &Hole| {
            a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
        };
        for (i, p) in cut.iter().enumerate() {
            assert!(!overlaps(p, &figure));
            assert!(cut[i + 1..].iter().all(|q| !overlaps(p, q)));
        }
    }

    #[test]
    fn holes_move_into_the_pages_own_coordinates() {
        // A page below a 40pt bar and right of a 200pt sidebar, 600×500.
        let page = (200.0, 40.0, 600.0, 500.0);
        // The figure near the window's bottom-right corner, over the page.
        let figure = hole(700.0, 460.0, 64.0, 64.0, 0.0);
        assert_eq!(holes_in_page(&[figure], page), [hole(500.0, 420.0, 64.0, 64.0, 0.0)]);
        // Half off the page's right edge: kept, not clipped.
        let edge = hole(780.0, 100.0, 64.0, 64.0, 8.0);
        assert_eq!(holes_in_page(&[edge], page), [hole(580.0, 60.0, 64.0, 64.0, 8.0)]);
        // Over the sidebar, or just touching the page's edge: no hole.
        let sidebar = hole(20.0, 460.0, 64.0, 64.0, 0.0);
        let touching = hole(136.0, 100.0, 64.0, 64.0, 0.0);
        assert!(holes_in_page(&[sidebar, touching], page).is_empty());
        // Zero area (an empty bubble mid-layout): no hole.
        assert!(holes_in_page(&[hole(300.0, 100.0, 0.0, 40.0, 0.0)], page).is_empty());
        // The badge's pill radius (`rounded_full`) clamps to half its height.
        let badge = hole(500.0, 300.0, 120.0, 20.0, f32::MAX);
        assert_eq!(holes_in_page(&[badge], page), [hole(300.0, 260.0, 120.0, 20.0, 10.0)]);
        assert_eq!(holes_in_page(&[hole(300.0, 100.0, 10.0, 40.0, -3.0)], page)[0].radius, 0.0);
        // Order is kept.
        assert_eq!(holes_in_page(&[figure, sidebar, edge], page).len(), 2);
    }

    #[test]
    fn a_point_is_in_a_hole_only_inside_its_rounded_rect() {
        let holes = [hole(100.0, 100.0, 64.0, 64.0, 0.0), hole(300.0, 50.0, 230.0, 80.0, 8.0)];
        assert!(in_any_hole(&holes, 100.0, 100.0));
        assert!(in_any_hole(&holes, 163.9, 163.9));
        assert!(in_any_hole(&holes, 400.0, 90.0));
        // Just outside each edge.
        assert!(!in_any_hole(&holes, 99.9, 120.0));
        assert!(!in_any_hole(&holes, 164.0, 120.0));
        assert!(!in_any_hole(&holes, 120.0, 164.0));
        // Between the two, and with no holes at all.
        assert!(!in_any_hole(&holes, 200.0, 100.0));
        assert!(!in_any_hole(&[], 120.0, 120.0));
        // The bubble's corner, cut by its 8pt radius: the very corner is
        // the page's, a point inside the arc is the bubble's.
        assert!(!in_any_hole(&holes, 300.5, 50.5));
        assert!(in_any_hole(&holes, 303.0, 53.0));
        assert!(in_any_hole(&holes, 300.5, 58.0));
    }

    #[test]
    fn the_mask_changes_only_when_its_holes_or_size_do() {
        let a = hole(270.0, 400.0, 230.0, 60.0, 8.0);
        let mask = page_mask(vec![a], None, 600.0, 500.0);
        assert_eq!(
            mask,
            Some(PageMask { width: 600.0, height: 500.0, holes: vec![a], sprite: None })
        );
        // No holes and no sprite is no mask.
        assert_eq!(page_mask(Vec::new(), None, 600.0, 500.0), None);
        assert!(!mask_changed(None, None));
        // Every frame of a resting conductor: nothing to do.
        assert!(!mask_changed(mask.as_ref(), mask.as_ref()));
        let noise = page_mask(vec![hole(270.001, 400.0, 230.0, 60.0, 8.0)], None, 600.0, 500.0);
        assert!(!mask_changed(mask.as_ref(), noise.as_ref()));
        // A hole appears, goes, moves, or another opens.
        assert!(mask_changed(None, mask.as_ref()));
        assert!(mask_changed(mask.as_ref(), None));
        let moved = page_mask(vec![hole(269.0, 400.0, 230.0, 60.0, 8.0)], None, 600.0, 500.0);
        assert!(mask_changed(mask.as_ref(), moved.as_ref()));
        let badge = hole(300.0, 260.0, 120.0, 20.0, 10.0);
        let opened = page_mask(vec![badge, a], None, 600.0, 500.0);
        assert!(mask_changed(mask.as_ref(), opened.as_ref()));
        // The page resized under a still conductor: the outer rect moved.
        let taller = page_mask(vec![a], None, 600.0, 520.0);
        assert!(mask_changed(mask.as_ref(), taller.as_ref()));
    }

    fn sprite(frame: usize, x: f32, y: f32) -> SpriteMask {
        SpriteMask { frame, rect: hole(x, y, 88.0, 88.0, 0.0) }
    }

    #[test]
    fn a_new_sprite_frame_swaps_the_image_and_a_move_reshapes_the_mask() {
        let bubble = hole(270.0, 400.0, 230.0, 60.0, 8.0);
        let at = |frame: usize, x: f32, holes: Vec<Hole>| {
            page_mask(holes, Some(sprite(frame, x, 420.0)), 600.0, 500.0)
        };
        let resting = at(7, 500.0, vec![]);
        // Him alone, no bubble or badge, is still a mask.
        assert!(resting.is_some());
        // The same picture in the same place: nothing to do at all.
        assert!(!mask_changed(resting.as_ref(), resting.as_ref()));
        assert!(!mask_frame_changed(resting.as_ref(), resting.as_ref()));
        // The next animation frame where he stands: only the image changes.
        let next = at(8, 500.0, vec![]);
        assert!(!mask_changed(resting.as_ref(), next.as_ref()));
        assert!(mask_frame_changed(resting.as_ref(), next.as_ref()));
        // Dragged, same picture: the shape changes, the image doesn't.
        let dragged = at(7, 480.0, vec![]);
        assert!(mask_changed(resting.as_ref(), dragged.as_ref()));
        assert!(!mask_frame_changed(resting.as_ref(), dragged.as_ref()));
        let noise = at(7, 500.001, vec![]);
        assert!(!mask_changed(resting.as_ref(), noise.as_ref()));
        // His bubble opens beside him: a shape change, the same picture.
        let talking = at(7, 500.0, vec![bubble]);
        assert!(mask_changed(resting.as_ref(), talking.as_ref()));
        assert!(!mask_frame_changed(resting.as_ref(), talking.as_ref()));
        // He arrives over the page, or leaves it (his bubble stays on it).
        let bubble_only = page_mask(vec![bubble], None, 600.0, 500.0);
        assert!(mask_changed(bubble_only.as_ref(), talking.as_ref()));
        assert!(mask_frame_changed(bubble_only.as_ref(), talking.as_ref()));
        assert!(mask_changed(talking.as_ref(), bubble_only.as_ref()));
        assert!(mask_frame_changed(talking.as_ref(), bubble_only.as_ref()));
        assert!(mask_frame_changed(None, resting.as_ref()));
        assert!(mask_frame_changed(resting.as_ref(), None));
        assert!(!mask_frame_changed(None, None));
        assert!(!mask_frame_changed(bubble_only.as_ref(), bubble_only.as_ref()));
    }

    #[test]
    fn the_sprites_mask_goes_where_gpui_draws_him_on_the_page() {
        // gpui rounds each edge to device pixels, half toward zero.
        let snapped = snap_to_device(hole(700.3, 460.25, 88.0, 88.0, 0.0), 2.0);
        assert_eq!(snapped, hole(700.5, 460.0, 88.0, 88.0, 0.0));
        let snapped = snap_to_device(hole(700.3, 460.7, 88.0, 88.0, 0.0), 1.0);
        assert_eq!(snapped, hole(700.0, 461.0, 88.0, 88.0, 0.0));
        // Already on the grid: unchanged.
        let on_grid = hole(700.5, 460.0, 88.0, 88.0, 0.0);
        assert_eq!(snap_to_device(on_grid, 2.0), on_grid);

        // Into the page's own coordinates, as holes go (`holes_in_page`).
        let page = (200.0, 40.0, 600.0, 500.0);
        let him = SpriteMask { frame: 3, rect: on_grid };
        assert_eq!(
            sprite_in_page(him, page),
            Some(SpriteMask { frame: 3, rect: hole(500.5, 420.0, 88.0, 88.0, 0.0) })
        );
        // Half off the page: kept whole. Over the sidebar: none.
        let edge = SpriteMask { frame: 3, rect: hole(760.0, 100.0, 88.0, 88.0, 0.0) };
        assert_eq!(sprite_in_page(edge, page).map(|s| s.rect.x), Some(560.0));
        let sidebar = SpriteMask { frame: 3, rect: hole(20.0, 460.0, 88.0, 88.0, 0.0) };
        assert_eq!(sprite_in_page(sidebar, page), None);

        // The image's layer overhangs his rect by its padding: 2px of a
        // 176px frame drawn in 88pt is 1pt.
        let rect = hole(500.5, 420.0, 88.0, 88.0, 0.0);
        assert_eq!(sprite_layer_rect(rect, 176, 176), hole(499.5, 419.0, 90.0, 90.0, 0.0));
        // Drawn at 1px a point, 2px is 2pt.
        assert_eq!(sprite_layer_rect(rect, 88, 88), hole(498.5, 418.0, 92.0, 92.0, 0.0));
    }

    #[test]
    fn clicks_anywhere_in_his_rect_still_go_to_gpui() {
        let bubble = hole(270.0, 400.0, 230.0, 60.0, 8.0);
        let mask = page_mask(vec![bubble], Some(sprite(1, 500.0, 420.0)), 600.0, 500.0).unwrap();
        // His rect's corners are transparent, and still his to grab.
        assert!(mask.hit(500.0, 420.0));
        assert!(mask.hit(587.9, 507.9));
        assert!(!mask.hit(588.0, 450.0));
        assert!(!mask.hit(499.9, 470.0));
        // The bubble's hole, as before.
        assert!(mask.hit(300.0, 430.0));
        assert!(!mask.hit(100.0, 100.0));
        let no_sprite = page_mask(vec![bubble], None, 600.0, 500.0).unwrap();
        assert!(!no_sprite.hit(510.0, 430.0));
    }

    #[test]
    fn the_mask_image_keeps_the_page_where_he_is_transparent() {
        // 2×1 BGRA: an opaque pixel, then a transparent one.
        let px = [10, 20, 30, 255, 0, 0, 0, 0];
        let out = inverted_alpha(&px, 2, 1).unwrap();
        let pad = SPRITE_PAD_PX;
        let (w, h) = (2 + 2 * pad, 1 + 2 * pad);
        assert_eq!(out.len(), w * h * 2);
        let at = |x: usize, y: usize| (out[(y * w + x) * 2], out[(y * w + x) * 2 + 1]);
        // Opaque him cuts the page; transparent him keeps it.
        assert_eq!(at(pad, pad), (0, 0));
        assert_eq!(at(pad + 1, pad), (255, 255));
        // The padding all round keeps the page.
        for y in 0..h {
            for x in 0..w {
                if y != pad || !(pad..pad + 2).contains(&x) {
                    assert_eq!(at(x, y), (255, 255), "padding at {x},{y}");
                }
            }
        }

        // Partly covered edge pixels: straight alpha (colour above alpha)
        // and premultiplied (colour at most alpha) give the same mask, from
        // the alpha byte alone, and it is valid premultiplied gray (the
        // gray never exceeds its alpha).
        let straight = inverted_alpha(&[200, 220, 240, 64, 255, 255, 255, 191], 2, 1).unwrap();
        let premult = inverted_alpha(&[50, 55, 60, 64, 191, 191, 191, 191], 2, 1).unwrap();
        assert_eq!(straight, premult);
        let i = (pad * w + pad) * 2;
        assert_eq!(&straight[i..i + 4], &[191, 191, 64, 64]);
        assert!(straight.chunks(2).all(|p| p[0] <= p[1]));

        // Top row first, as the frame is: the rows don't swap.
        let two_rows = inverted_alpha(&[0, 0, 0, 255, 0, 0, 0, 0], 1, 2).unwrap();
        let w1 = 1 + 2 * pad;
        assert_eq!(two_rows[(pad * w1 + pad) * 2], 0);
        assert_eq!(two_rows[((pad + 1) * w1 + pad) * 2], 255);

        // Not a whole frame: nothing.
        assert_eq!(inverted_alpha(&px[..7], 2, 1), None);
        assert_eq!(inverted_alpha(&px, 3, 1), None);
    }

    #[test]
    fn the_monitor_acts_for_our_pages_and_inspectors_docked_beside_them() {
        use MonitorTarget::{Inspector, Page};
        // Views by address: a page's inner view, the page, its dock view,
        // its container, gpui's view; an inspector's inner view, its web
        // view, and (in its own window) that window's content view.
        let (inner, page, dock, container, gpui) = (10, 11, 12, 13, 14);
        let (insp_inner, insp, insp_frame) = (20, 21, 22);
        let pages = [page, 99];
        let containers = [container, 98];
        let target = |chain: &[usize], web: &[bool]| monitor_target(chain, web, &pages, &containers);
        // A click or the keyboard inside the page: the page.
        assert_eq!(
            target(&[inner, page, dock, container, gpui], &[false, true, false, false, false]),
            Some(Page(1))
        );
        assert_eq!(target(&[page, dock, container, gpui], &[true, false, false, false]), Some(Page(0)));
        // The inspector in its own window: a WKWebView too, but not ours.
        assert_eq!(target(&[insp_inner, insp, insp_frame], &[false, true, false]), None);
        // Docked beside the page, in its dock view: the inspector's web
        // view, never the page.
        assert_eq!(
            target(&[insp_inner, insp, dock, container, gpui], &[false, true, false, false, false]),
            Some(Inspector(1))
        );
        // A web view nested inside the inspector's (its own frames): the
        // outermost one below the container.
        assert_eq!(
            target(&[insp_inner, 30, insp, dock, container, gpui], &[false, true, true, false, false, false]),
            Some(Inspector(2))
        );
        // In our container but in no web view at all: nothing.
        assert_eq!(target(&[dock, container, gpui], &[false, false, false]), None);
        // gpui's own view (a hole, the address bar), and no page at all.
        assert_eq!(target(&[gpui], &[false]), None);
        assert_eq!(
            monitor_target(&[inner, page, dock, container, gpui], &[false, true, false, false, false], &[], &[]),
            None
        );
        assert_eq!(target(&[], &[]), None);
        // `web_views` shorter than the chain reads as "not a web view".
        assert_eq!(target(&[insp, dock, container], &[]), None);
    }

    #[test]
    fn a_docked_inspectors_side_is_read_from_the_frames() {
        // An unflipped 800 x 600 dock view, as WebKit lays it out.
        // Bottom: inspector (0,0,800,200), page above it (0,200,800,400).
        assert_eq!(dock_side((0.0, 0.0, 800.0, 200.0), (0.0, 200.0, 800.0, 400.0)), Some(DockSide::Bottom));
        // Right: page (0,0,500,600), inspector (500,0,300,600).
        assert_eq!(dock_side((500.0, 0.0, 300.0, 600.0), (0.0, 0.0, 500.0, 600.0)), Some(DockSide::Right));
        // Left: inspector (0,0,300,600), page (300,0,500,600).
        assert_eq!(dock_side((0.0, 0.0, 300.0, 600.0), (300.0, 0.0, 500.0, 600.0)), Some(DockSide::Left));
        // Fractional edges a half point off still read.
        assert_eq!(dock_side((0.0, 0.0, 300.4, 600.0), (300.0, 0.0, 500.0, 600.0)), Some(DockSide::Left));
        // Overlapping (WebKit mid-move, or the page not yet shrunk): unknown.
        assert_eq!(dock_side((0.0, 0.0, 800.0, 200.0), (0.0, 0.0, 800.0, 600.0)), None);
        // Above the page would be a flipped split: never a side WebKit
        // docks on in an unflipped view.
        assert_eq!(dock_side((0.0, 400.0, 800.0, 200.0), (0.0, 0.0, 800.0, 400.0)), None);
        // An empty inspector frame says nothing.
        assert_eq!(dock_side((0.0, 0.0, 0.0, 0.0), (0.0, 0.0, 800.0, 600.0)), None);
    }

    #[test]
    fn an_inspectors_place_comes_from_its_window_and_superview() {
        use InspectorPlace::{Docked, DockedElsewhere, NotPlaced, OwnWindow};
        let right = Some(DockSide::Right);
        // (same window as the page?, beside the page?, side) -> place.
        assert_eq!(place_of(None, false, None), NotPlaced);
        assert_eq!(place_of(None, true, right), NotPlaced);
        assert_eq!(place_of(Some(false), false, None), OwnWindow);
        assert_eq!(place_of(Some(false), true, right), OwnWindow);
        assert_eq!(place_of(Some(true), true, right), Docked(right));
        assert_eq!(place_of(Some(true), true, None), Docked(None));
        assert_eq!(place_of(Some(true), false, right), DockedElsewhere);
    }

    #[test]
    fn webkit_sizes_the_page_only_while_an_inspector_is_docked() {
        assert_eq!(page_sizer(false), PageSizer::Us);
        assert_eq!(page_sizer(true), PageSizer::WebKit);
    }

    #[test]
    fn cancellations_are_not_failures() {
        assert!(is_benign_failure("NSURLErrorDomain", -999));
        assert!(is_benign_failure("WebKitErrorDomain", 102));
        assert!(is_benign_failure("WebKitErrorDomain", 204));
        // Connection refused: the dev server isn't up yet. A real failure.
        assert!(!is_benign_failure("NSURLErrorDomain", -1004));
        assert!(!is_benign_failure("WebKitErrorDomain", -999));
    }
}
