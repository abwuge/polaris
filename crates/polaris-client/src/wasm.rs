//! wasm32 (web-sys::WebSocket) implementation.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use polaris_protocol::{Command, ServerEvent};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{ErrorEvent, MessageEvent, WebSocket};

use crate::{ClientError, ConnectOptions, SeqGen, encode_command, frame_command, make_hello, parse_event};

pub struct Client {
    seq: SeqGen,
    ws: WebSocket,
    inbox: Rc<RefCell<Vec<ServerEvent>>>,
    /// Holds onto the JS closures so they don't get dropped.
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(ErrorEvent)>,
    _on_close: Closure<dyn FnMut(web_sys::CloseEvent)>,
}

// Slint runs single-threaded on wasm; web-sys types aren't Send/Sync but that
// matches our usage.
unsafe impl Send for Client {}
unsafe impl Sync for Client {}

impl Client {
    /// Open the websocket and send Hello. Returns once the socket is OPEN
    /// and Hello has been sent. The HelloAccepted is delivered through the
    /// regular event stream.
    pub async fn connect(opts: ConnectOptions) -> Result<Arc<Self>, ClientError> {
        use wasm_bindgen_futures::JsFuture;

        let ws = WebSocket::new(&opts.url)
            .map_err(|e| ClientError::Connection(format!("{:?}", e)))?;

        let inbox: Rc<RefCell<Vec<ServerEvent>>> = Rc::new(RefCell::new(Vec::new()));

        let inbox_msg = inbox.clone();
        let on_message = Closure::wrap(Box::new(move |ev: MessageEvent| {
            if let Ok(t) = ev.data().dyn_into::<js_sys::JsString>() {
                let text: String = t.into();
                match parse_event(&text) {
                    Ok(frame) => inbox_msg.borrow_mut().push(frame.payload),
                    Err(e) => web_sys::console::warn_1(&format!("decode: {e}").into()),
                }
            }
        }) as Box<dyn FnMut(MessageEvent)>);
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
            web_sys::console::error_1(&format!("ws error: {}", ev.message()).into());
        }) as Box<dyn FnMut(ErrorEvent)>);
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        let on_close = Closure::wrap(Box::new(move |ev: web_sys::CloseEvent| {
            web_sys::console::log_1(
                &format!("ws closed: code={} reason={}", ev.code(), ev.reason()).into(),
            );
        }) as Box<dyn FnMut(web_sys::CloseEvent)>);
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        // Wait for OPEN. There's no Promise on WebSocket open, so we poll.
        for _ in 0..200 {
            match ws.ready_state() {
                WebSocket::OPEN => break,
                WebSocket::CLOSING | WebSocket::CLOSED => {
                    return Err(ClientError::Connection("socket closed before open".into()));
                }
                _ => sleep_ms(25).await,
            }
        }
        if ws.ready_state() != WebSocket::OPEN {
            return Err(ClientError::Connection("websocket open timeout".into()));
        }

        let _ = JsFuture::from(js_sys::Promise::resolve(&js_sys::JsString::from("ok"))).await;

        let seq = SeqGen::default();
        let hello = frame_command(seq.next(), make_hello(&opts));
        let text = encode_command(&hello)?;
        ws.send_with_str(&text)
            .map_err(|e| ClientError::Connection(format!("send hello: {:?}", e)))?;

        Ok(Arc::new(Self {
            seq,
            ws,
            inbox,
            _on_message: on_message,
            _on_error: on_error,
            _on_close: on_close,
        }))
    }

    pub fn send(&self, command: Command) -> Result<u64, ClientError> {
        let seq = self.seq.next();
        let frame = frame_command(seq, command);
        let text = encode_command(&frame)?;
        self.ws
            .send_with_str(&text)
            .map_err(|e| ClientError::Connection(format!("send: {:?}", e)))?;
        Ok(seq)
    }

    /// Drain everything received since the last call. The wasm version is
    /// pull-only (Slint event loop is single-threaded).
    pub fn try_drain(&self) -> Vec<ServerEvent> {
        std::mem::take(&mut *self.inbox.borrow_mut())
    }

    pub fn ready_state(&self) -> u16 {
        self.ws.ready_state()
    }
}

async fn sleep_ms(ms: i32) {
    use wasm_bindgen_futures::JsFuture;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(win) = web_sys::window() {
            let _ = win
                .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}
