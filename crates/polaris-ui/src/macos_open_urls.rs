use std::sync::OnceLock;

use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{sel, MainThreadMarker};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSArray, NSURL};

type OpenUrls = unsafe extern "C-unwind" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>);
static TAO_OPEN_URLS: OnceLock<OpenUrls> = OnceLock::new();

pub(crate) fn install() {
    let main_thread = MainThreadMarker::new().expect("install URL filter on the main thread");
    let app = NSApplication::sharedApplication(main_thread);
    let delegate = app.delegate().expect("Tao installed the app delegate");
    let object: &AnyObject = delegate.as_ref();
    let method = object
        .class()
        .instance_method(sel!(application:openURLs:))
        .expect("Tao app delegate handles open URLs");

    // Tao 0.35 parses NSURL with url::Url before emitting Opened, which erases
    // dot segments and empty authority fields. Check the original spelling
    // first and hand accepted NSURLs back to Tao's normal event path.
    TAO_OPEN_URLS.get_or_init(|| unsafe {
        // The delegate is Tao's and both implementations have the signature
        // of NSApplicationDelegate's application:openURLs: selector.
        let original = method.set_implementation(std::mem::transmute::<OpenUrls, Imp>(filter));
        std::mem::transmute::<Imp, OpenUrls>(original)
    });
}

fn canonical_urls(urls: &NSArray<NSURL>) -> objc2::rc::Retained<NSArray<NSURL>> {
    let mut accepted = urls.to_vec();
    accepted.retain(|url| {
        url.absoluteString()
            .is_some_and(|url| crate::conversation_link::parse(&url.to_string()).is_some())
    });
    NSArray::from_retained_slice(&accepted)
}

unsafe extern "C-unwind" fn filter(
    delegate: &AnyObject,
    selector: Sel,
    app: &NSApplication,
    urls: &NSArray<NSURL>,
) {
    let accepted = canonical_urls(urls);
    if accepted.count() != 0 {
        // The receiver and selector are unchanged, and the new array is live
        // for the duration of the original method call.
        unsafe {
            TAO_OPEN_URLS.get().expect("Tao open URL handler installed")(
                delegate, selector, app, &accepted,
            )
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSString;

    #[test]
    fn filters_noncanonical_nsurls_before_tao_normalizes_them() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let canonical = format!("polaris://conversation/{uuid}");
        let urls = [
            canonical.clone(),
            format!("polaris://conversation/extra/../{uuid}"),
            format!("polaris://@conversation/{uuid}"),
            format!("polaris://conversation:/{uuid}"),
            format!("POLARIS://conversation/{uuid}"),
        ]
        .map(|url| NSURL::URLWithString(&NSString::from_str(&url)).expect("parse test NSURL"));
        let accepted = canonical_urls(&NSArray::from_retained_slice(&urls));
        assert_eq!(accepted.count(), 1);
        assert_eq!(
            accepted
                .objectAtIndex(0)
                .absoluteString()
                .unwrap()
                .to_string(),
            canonical
        );
    }
}
