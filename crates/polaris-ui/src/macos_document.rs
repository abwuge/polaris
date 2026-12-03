use std::cell::Cell;

use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::sel;
use wry::WebViewExtMacOS;

#[derive(Clone, Copy, Default)]
pub(crate) struct Document {
    pub generation: u64,
    pub committed: bool,
}

thread_local! {
    static DOCUMENT: Cell<Document> = Cell::new(Document::default());
}

pub(crate) fn current() -> Document {
    DOCUMENT.get()
}

pub(crate) fn commit() {
    DOCUMENT.set(Document {
        committed: true,
        ..current()
    });
}

pub(crate) fn install(webview: &wry::WebView) {
    let view = webview.webview();
    // SAFETY: Wry creates this view and its navigation delegate on the main
    // thread. Add only the optional provisional-start method missing in Wry
    // 0.55; Wry still owns all its existing navigation callbacks.
    unsafe {
        let delegate = view.navigationDelegate().expect("Wry navigation delegate");
        let object: &AnyObject = delegate.as_ref();
        let selector = sel!(webView:didStartProvisionalNavigation:);
        type Start = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, *const AnyObject);
        let implementation = std::mem::transmute::<Start, Imp>(did_start);
        assert!(objc2::ffi::class_addMethod(
            std::ptr::from_ref(object.class()).cast_mut(),
            selector,
            implementation,
            c"v@:@@".as_ptr(),
        )
        .as_bool());
        // WebKit caches which optional callbacks the delegate implements.
        view.setNavigationDelegate(None);
        view.setNavigationDelegate(Some(&delegate));
    }
}

extern "C-unwind" fn did_start(_: &AnyObject, _: Sel, _: &AnyObject, _: *const AnyObject) {
    // WebKit reports this only for main-frame document navigations, not
    // subframes or same-document fragment changes.
    DOCUMENT.set(Document {
        generation: current().generation + 1,
        committed: false,
    });
}
