//! wasm32 implementation for WebSocket and WebRTC DataChannel transports.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use polaris_protocol::{Command, ServerEvent};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use web_sys::{
    CustomEvent, CustomEventInit, ErrorEvent, MessageEvent, RtcConfiguration, RtcDataChannel,
    RtcDataChannelState, RtcDataChannelType, RtcIceCandidateInit, RtcIceServer, RtcPeerConnection,
    RtcPeerConnectionIceEvent, RtcSdpType, RtcSessionDescriptionInit, WebSocket,
};

use crate::{
    encode_command, frame_command, make_hello, parse_event, ClientError, ConnectOptions, SeqGen,
    Transport,
};

pub struct Client {
    seq: SeqGen,
    transport: ClientTransport,
    inbox: Rc<RefCell<Vec<ServerEvent>>>,
    _closures: Vec<Closure<dyn FnMut(JsValue)>>,
    _ws_closures: Vec<Closure<dyn FnMut(MessageEvent)>>,
    _pc: Option<RtcPeerConnection>,
    _signaling: Option<WebSocket>,
}

enum ClientTransport {
    WebSocket(WebSocket),
    DataChannel(RtcDataChannel),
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
        match opts.transport {
            Transport::WebSocket => Self::connect_ws(opts).await,
            Transport::WebRtcDirect => Self::connect_webrtc_direct(opts).await,
        }
    }

    async fn connect_ws(opts: ConnectOptions) -> Result<Arc<Self>, ClientError> {
        use wasm_bindgen_futures::JsFuture;

        let ws =
            WebSocket::new(&opts.url).map_err(|e| ClientError::Connection(format!("{:?}", e)))?;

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
            transport: ClientTransport::WebSocket(ws),
            inbox,
            _closures: Vec::new(),
            _ws_closures: vec![on_message],
            _pc: None,
            _signaling: None,
        }))
    }

    async fn connect_webrtc_direct(opts: ConnectOptions) -> Result<Arc<Self>, ClientError> {
        let inbox: Rc<RefCell<Vec<ServerEvent>>> = Rc::new(RefCell::new(Vec::new()));
        emit_connection_status("connecting", "opening signaling socket");
        let signaling = WebSocket::new(&opts.url)
            .map_err(|e| ClientError::Connection(format!("signaling: {:?}", e)))?;

        wait_ws_open(&signaling, "signaling").await?;
        emit_connection_status("signaling-open", "signaling socket open");

        let pc = RtcPeerConnection::new_with_configuration(&rtc_config())
            .map_err(|e| ClientError::Connection(format!("peer connection: {:?}", e)))?;
        let dc = pc.create_data_channel("polaris");
        dc.set_binary_type(RtcDataChannelType::Arraybuffer);

        let mut closures: Vec<Closure<dyn FnMut(JsValue)>> = Vec::new();
        let mut ws_closures: Vec<Closure<dyn FnMut(MessageEvent)>> = Vec::new();

        let signal_for_ice = signaling.clone();
        let on_ice = Closure::wrap(Box::new(move |ev: JsValue| {
            let Ok(ev) = ev.dyn_into::<RtcPeerConnectionIceEvent>() else {
                return;
            };
            let Some(candidate) = ev.candidate() else {
                return;
            };
            let msg = js_sys::Object::new();
            let _ = js_sys::Reflect::set(
                &msg,
                &JsValue::from_str("type"),
                &JsValue::from_str("webrtc_candidate"),
            );
            let _ =
                js_sys::Reflect::set(&msg, &JsValue::from_str("candidate"), &candidate.to_json());
            if let Ok(Some(text)) = js_sys::JSON::stringify(&msg).map(|s| s.as_string()) {
                emit_connection_status("ice-candidate", "sending browser ICE candidate");
                let _ = signal_for_ice.send_with_str(&text);
            }
        }) as Box<dyn FnMut(JsValue)>);
        pc.set_onicecandidate(Some(on_ice.as_ref().unchecked_ref()));
        closures.push(on_ice);

        let inbox_msg = inbox.clone();
        let on_dc_message = Closure::wrap(Box::new(move |ev: JsValue| {
            let Ok(ev) = ev.dyn_into::<MessageEvent>() else {
                return;
            };
            if let Ok(t) = ev.data().dyn_into::<js_sys::JsString>() {
                let text: String = t.into();
                match parse_event(&text) {
                    Ok(frame) => inbox_msg.borrow_mut().push(frame.payload),
                    Err(e) => web_sys::console::warn_1(&format!("datachannel decode: {e}").into()),
                }
            }
        }) as Box<dyn FnMut(JsValue)>);
        dc.set_onmessage(Some(on_dc_message.as_ref().unchecked_ref()));
        closures.push(on_dc_message);

        let on_dc_error = Closure::wrap(Box::new(move |ev: JsValue| {
            web_sys::console::error_1(&format!("datachannel error: {:?}", ev).into());
        }) as Box<dyn FnMut(JsValue)>);
        dc.set_onerror(Some(on_dc_error.as_ref().unchecked_ref()));
        closures.push(on_dc_error);

        let answer_cell: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let signal_done: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let pc_for_signal = pc.clone();
        let answer_cell2 = answer_cell.clone();
        let signal_done2 = signal_done.clone();
        let on_signal_message = Closure::wrap(Box::new(move |ev: MessageEvent| {
            let Ok(t) = ev.data().dyn_into::<js_sys::JsString>() else {
                return;
            };
            let text: String = t.into();
            let Ok(value) = js_sys::JSON::parse(&text) else {
                return;
            };
            let typ = js_sys::Reflect::get(&value, &JsValue::from_str("type"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            match typ.as_str() {
                "webrtc_answer" => {
                    if let Some(sdp) = js_sys::Reflect::get(&value, &JsValue::from_str("sdp"))
                        .ok()
                        .and_then(|v| v.as_string())
                    {
                        emit_connection_status("answer-received", "received WebRTC answer");
                        *answer_cell2.borrow_mut() = Some(sdp);
                    }
                }
                "webrtc_candidate" => {
                    if let Ok(candidate) =
                        js_sys::Reflect::get(&value, &JsValue::from_str("candidate"))
                    {
                        if !candidate.is_undefined() && !candidate.is_null() {
                            emit_connection_status(
                                "ice-candidate",
                                "received server ICE candidate",
                            );
                            let init: RtcIceCandidateInit = candidate.unchecked_into();
                            let _ = pc_for_signal
                                .add_ice_candidate_with_opt_rtc_ice_candidate_init(Some(&init));
                        }
                    }
                }
                "webrtc_complete" => {
                    let status = js_sys::Reflect::get(&value, &JsValue::from_str("status"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_default();
                    emit_connection_status("signaling-complete", &status);
                    *signal_done2.borrow_mut() = Some(status);
                }
                "error" => {
                    let message = js_sys::Reflect::get(&value, &JsValue::from_str("message"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_else(|| "signaling error".into());
                    emit_connection_status("failed", &message);
                    *signal_done2.borrow_mut() = Some(format!("error:{message}"));
                }
                _ => {
                    if let Some(message) = polaris_rejection_reason(&value) {
                        let detail = format!("p2p root rejected signaling: {message}");
                        emit_connection_status("failed", &detail);
                        *signal_done2.borrow_mut() = Some(format!("error:{detail}"));
                    } else {
                        let summary = text.chars().take(180).collect::<String>();
                        emit_connection_status("unexpected-signaling", &summary);
                    }
                }
            }
        }) as Box<dyn FnMut(MessageEvent)>);
        signaling.set_onmessage(Some(on_signal_message.as_ref().unchecked_ref()));
        ws_closures.push(on_signal_message);

        emit_connection_status("offer", "creating WebRTC offer");
        let offer = wasm_bindgen_futures::JsFuture::from(pc.create_offer())
            .await
            .map_err(|e| ClientError::Connection(format!("create offer: {:?}", e)))?;
        let offer_desc: web_sys::RtcSessionDescription = offer.unchecked_into();
        let offer_init = RtcSessionDescriptionInit::new(RtcSdpType::Offer);
        offer_init.set_sdp(&offer_desc.sdp());
        wasm_bindgen_futures::JsFuture::from(pc.set_local_description(&offer_init))
            .await
            .map_err(|e| ClientError::Connection(format!("set local offer: {:?}", e)))?;

        let msg = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &msg,
            &JsValue::from_str("type"),
            &JsValue::from_str("webrtc_offer"),
        );
        let _ = js_sys::Reflect::set(
            &msg,
            &JsValue::from_str("session"),
            &JsValue::from_str(&opts.token),
        );
        let _ = js_sys::Reflect::set(
            &msg,
            &JsValue::from_str("secret"),
            &JsValue::from_str(&opts.token),
        );
        let _ = js_sys::Reflect::set(
            &msg,
            &JsValue::from_str("sdp"),
            &JsValue::from_str(&offer_desc.sdp()),
        );
        let offer_text = js_sys::JSON::stringify(&msg)
            .ok()
            .and_then(|s| s.as_string())
            .ok_or_else(|| ClientError::Encode("signaling offer".into()))?;
        emit_connection_status("offer-sent", "sent WebRTC offer");
        signaling
            .send_with_str(&offer_text)
            .map_err(|e| ClientError::Connection(format!("send offer: {:?}", e)))?;

        emit_connection_status("waiting-answer", "waiting for WebRTC answer");
        let answer_sdp = wait_for_answer(answer_cell, signal_done.clone()).await?;
        let answer_init = RtcSessionDescriptionInit::new(RtcSdpType::Answer);
        answer_init.set_sdp(&answer_sdp);
        wasm_bindgen_futures::JsFuture::from(pc.set_remote_description(&answer_init))
            .await
            .map_err(|e| ClientError::Connection(format!("set remote answer: {:?}", e)))?;

        emit_connection_status("waiting-datachannel", "waiting for direct data channel");
        wait_data_channel_open(&dc).await?;
        emit_connection_status("datachannel-open", "direct data channel open");

        let seq = SeqGen::default();
        let hello = frame_command(seq.next(), make_hello(&opts));
        let text = encode_command(&hello)?;
        dc.send_with_str(&text)
            .map_err(|e| ClientError::Connection(format!("send hello: {:?}", e)))?;
        emit_connection_status("hello-sent", "sent Polaris hello over data channel");

        Ok(Arc::new(Self {
            seq,
            transport: ClientTransport::DataChannel(dc),
            inbox,
            _closures: closures,
            _ws_closures: ws_closures,
            _pc: Some(pc),
            _signaling: Some(signaling),
        }))
    }

    pub fn send(&self, command: Command) -> Result<u64, ClientError> {
        let seq = self.seq.next();
        let frame = frame_command(seq, command);
        let text = encode_command(&frame)?;
        match &self.transport {
            ClientTransport::WebSocket(ws) => ws
                .send_with_str(&text)
                .map_err(|e| ClientError::Connection(format!("send: {:?}", e)))?,
            ClientTransport::DataChannel(dc) => dc
                .send_with_str(&text)
                .map_err(|e| ClientError::Connection(format!("send: {:?}", e)))?,
        }
        Ok(seq)
    }

    /// Drain everything received since the last call. The wasm version is
    /// pull-only (Slint event loop is single-threaded).
    pub fn try_drain(&self) -> Vec<ServerEvent> {
        std::mem::take(&mut *self.inbox.borrow_mut())
    }

    pub fn ready_state(&self) -> u16 {
        match &self.transport {
            ClientTransport::WebSocket(ws) => ws.ready_state(),
            ClientTransport::DataChannel(dc) => dc.ready_state() as u16,
        }
    }
}

fn rtc_config() -> RtcConfiguration {
    let config = RtcConfiguration::new();
    let ice_server = RtcIceServer::new();
    ice_server.set_urls_str("stun:stun.l.google.com:19302");
    let servers = js_sys::Array::new();
    servers.push(&ice_server);
    config.set_ice_servers(&servers);
    config
}

async fn wait_ws_open(ws: &WebSocket, label: &str) -> Result<(), ClientError> {
    for _ in 0..400 {
        match ws.ready_state() {
            WebSocket::OPEN => return Ok(()),
            WebSocket::CLOSING | WebSocket::CLOSED => {
                return Err(ClientError::Connection(format!(
                    "{label} socket closed before open"
                )));
            }
            _ => sleep_ms(25).await,
        }
    }
    Err(ClientError::Connection(format!("{label} open timeout")))
}

async fn wait_for_answer(
    answer: Rc<RefCell<Option<String>>>,
    done: Rc<RefCell<Option<String>>>,
) -> Result<String, ClientError> {
    for _ in 0..800 {
        if let Some(answer) = answer.borrow_mut().take() {
            return Ok(answer);
        }
        if let Some(status) = done.borrow().clone() {
            if let Some(message) = status.strip_prefix("error:") {
                return Err(ClientError::Connection(message.to_string()));
            }
        }
        sleep_ms(25).await;
    }
    Err(ClientError::Connection("webrtc answer timeout".into()))
}

async fn wait_data_channel_open(dc: &RtcDataChannel) -> Result<(), ClientError> {
    for _ in 0..800 {
        match dc.ready_state() {
            RtcDataChannelState::Open => return Ok(()),
            RtcDataChannelState::Closing | RtcDataChannelState::Closed => {
                return Err(ClientError::Connection(
                    "datachannel closed before open".into(),
                ));
            }
            _ => sleep_ms(25).await,
        }
    }
    Err(ClientError::Connection("datachannel open timeout".into()))
}

async fn sleep_ms(ms: i32) {
    use wasm_bindgen_futures::JsFuture;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(win) = web_sys::window() {
            let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}

fn polaris_rejection_reason(value: &JsValue) -> Option<String> {
    let payload = js_sys::Reflect::get(value, &JsValue::from_str("payload")).ok()?;
    let payload_type = js_sys::Reflect::get(&payload, &JsValue::from_str("type"))
        .ok()
        .and_then(|v| v.as_string())?;
    if payload_type != "hello_rejected" {
        return None;
    }
    js_sys::Reflect::get(&payload, &JsValue::from_str("reason"))
        .ok()
        .and_then(|v| v.as_string())
        .or_else(|| Some("signaling websocket was handled as a Polaris protocol socket".into()))
}

fn emit_connection_status(stage: &str, detail: &str) {
    let msg = format!("{stage}: {detail}");
    web_sys::console::log_1(&format!("polaris connection {msg}").into());

    let Some(win) = web_sys::window() else {
        return;
    };

    let record = js_sys::Object::new();
    let _ = js_sys::Reflect::set(
        &record,
        &JsValue::from_str("stage"),
        &JsValue::from_str(stage),
    );
    let _ = js_sys::Reflect::set(
        &record,
        &JsValue::from_str("detail"),
        &JsValue::from_str(detail),
    );
    let _ = js_sys::Reflect::set(
        &record,
        &JsValue::from_str("at"),
        &JsValue::from_f64(js_sys::Date::now()),
    );

    let trace_key = JsValue::from_str("POLARIS_CONNECTION_TRACE");
    let trace = match js_sys::Reflect::get(&win, &trace_key)
        .ok()
        .filter(|v| js_sys::Array::is_array(v))
    {
        Some(existing) => existing.unchecked_into::<js_sys::Array>(),
        None => {
            let arr = js_sys::Array::new();
            let _ = js_sys::Reflect::set(&win, &trace_key, &arr);
            arr
        }
    };
    trace.push(&record);

    let init = CustomEventInit::new();
    init.set_detail(&record);
    if let Ok(event) = CustomEvent::new_with_event_init_dict("polaris-connection-status", &init) {
        let _ = win.dispatch_event(&event);
    }
}
