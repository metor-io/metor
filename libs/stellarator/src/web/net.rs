//! TCP for the browser, tunneled through a WebSocket proxy.
//!
//! A page can't open sockets, so [`TcpStream::connect`] opens a WebSocket to
//! the tunnel set with [`set_tunnel`], naming the address to dial in a
//! `target` query parameter; the proxy dials it and relays raw bytes both
//! ways as binary messages. Everything above the stream (framing, the
//! protocol) is the same as on a native socket.

use std::{
    cell::RefCell,
    collections::VecDeque,
    future::poll_fn,
    net::SocketAddr,
    rc::Rc,
    sync::Mutex,
    task::{Poll, Waker},
};

use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{BinaryType, CloseEvent, Event, MessageEvent, WebSocket};

use crate::{
    BufResult, Error,
    buf::{IoBuf, IoBufMut, deref, deref_mut},
    io::{AsyncRead, AsyncWrite},
};

static TUNNEL: Mutex<Option<String>> = Mutex::new(None);

/// Sets the WebSocket URL of the TCP tunnel every later
/// [`TcpStream::connect`] dials through, such as `ws://localhost:2250/tcp`.
pub fn set_tunnel(url: impl Into<String>) {
    *TUNNEL.lock().unwrap() = Some(url.into());
}

/// The tunnel URL [`set_tunnel`] set, if any.
pub fn tunnel() -> Option<String> {
    TUNNEL.lock().unwrap().clone()
}

#[derive(Default)]
struct State {
    open: bool,
    closed: bool,
    error: Option<String>,
    /// Queued WebSocket binary frames and the read offset into the front chunk.
    /// Storing discrete chunks avoids copying into a contiguous ring buffer and
    /// releases peak-burst memory as soon as chunks are drained.
    rx: VecDeque<(Box<[u8]>, usize)>,
    /// The task waiting to read, or waiting for the socket to open.
    waker: Option<Waker>,
}

impl State {
    fn wake(&mut self) {
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }
}

struct Socket {
    ws: WebSocket,
    state: Rc<RefCell<State>>,
    _on_open: Closure<dyn FnMut(Event)>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
    _on_error: Closure<dyn FnMut(Event)>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onclose(None);
        self.ws.set_onerror(None);
        let _ = self.ws.close();
    }
}

/// A TCP connection carried over a WebSocket tunnel.
pub struct TcpStream {
    socket: Socket,
    peer: SocketAddr,
}

// SAFETY: the browser build is single-threaded (no `atomics` target
// feature), so the JS handles and `Rc`s inside are never reached from
// another thread. `Send` is required because the stream sits in the same
// `Arc` halves and `Send` futures as a native socket.
#[cfg(not(target_feature = "atomics"))]
unsafe impl Send for TcpStream {}
#[cfg(not(target_feature = "atomics"))]
unsafe impl Sync for TcpStream {}

fn io_error(msg: impl Into<String>) -> Error {
    Error::Io(std::io::Error::other(msg.into()))
}

impl TcpStream {
    pub async fn connect(addr: SocketAddr) -> Result<TcpStream, Error> {
        let tunnel =
            tunnel().ok_or_else(|| io_error("no TCP tunnel set (stellarator::net::set_tunnel)"))?;
        let target = String::from(js_sys::encode_uri_component(&addr.to_string()));
        let sep = if tunnel.contains('?') { '&' } else { '?' };
        let url = format!("{tunnel}{sep}target={target}");
        let ws = WebSocket::new(&url).map_err(|e| io_error(format!("{url}: {e:?}")))?;
        ws.set_binary_type(BinaryType::Arraybuffer);

        let state = Rc::new(RefCell::new(State::default()));
        let on_open = {
            let state = state.clone();
            Closure::<dyn FnMut(Event)>::new(move |_| {
                let mut state = state.borrow_mut();
                state.open = true;
                state.wake();
            })
        };
        let on_message = {
            let state = state.clone();
            Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
                if let Ok(buf) = event.data().dyn_into::<js_sys::ArrayBuffer>() {
                    let bytes = js_sys::Uint8Array::new(&buf).to_vec().into_boxed_slice();
                    if !bytes.is_empty() {
                        let mut state = state.borrow_mut();
                        state.rx.push_back((bytes, 0));
                        state.wake();
                    }
                }
            })
        };
        let on_close = {
            let state = state.clone();
            Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
                let mut state = state.borrow_mut();
                state.closed = true;
                if !state.open {
                    // Replace a generic `on_error` message with the specific close code/reason.
                    state.error = Some(format!(
                        "tunnel closed ({}): {}",
                        event.code(),
                        event.reason()
                    ));
                }
                state.wake();
            })
        };
        let on_error = {
            let state = state.clone();
            Closure::<dyn FnMut(Event)>::new(move |_| {
                let mut state = state.borrow_mut();
                if state.error.is_none() {
                    state.error = Some("tunnel error".into());
                }
                state.wake();
            })
        };
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        let socket = Socket {
            ws,
            state,
            _on_open: on_open,
            _on_message: on_message,
            _on_close: on_close,
            _on_error: on_error,
        };

        poll_fn(|cx| {
            let mut state = socket.state.borrow_mut();
            if state.open {
                Poll::Ready(Ok(()))
            } else if state.closed {
                let err = state.error.as_deref().unwrap_or("tunnel closed");
                Poll::Ready(Err(io_error(format!("connect {addr}: {err}"))))
            } else {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await?;
        Ok(TcpStream { socket, peer: addr })
    }

    pub async fn read<B: IoBufMut>(&self, mut buf: B) -> BufResult<usize, B> {
        let res = poll_fn(|cx| {
            let mut state = self.socket.state.borrow_mut();
            if !state.rx.is_empty() {
                let out = deref_mut(&mut buf);
                let mut written = 0;
                while written < out.len() {
                    let Some((chunk, offset)) = state.rx.front_mut() else {
                        break;
                    };
                    let avail = chunk.len() - *offset;
                    let take = avail.min(out.len() - written);
                    out[written..written + take].copy_from_slice(&chunk[*offset..*offset + take]);
                    written += take;
                    *offset += take;
                    if *offset == chunk.len() {
                        state.rx.pop_front();
                    }
                }
                Poll::Ready(Ok(written))
            } else if let Some(err) = &state.error {
                Poll::Ready(Err(io_error(err.clone())))
            } else if state.closed {
                Poll::Ready(Ok(0))
            } else {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await;
        (res, buf)
    }

    pub async fn write<B: IoBuf>(&self, buf: B) -> BufResult<usize, B> {
        let state = self.socket.state.borrow();
        if state.closed {
            return (Err(Error::EOF), buf);
        }
        drop(state);
        let bytes = deref(&buf);
        let res = self
            .socket
            .ws
            .send_with_u8_array(bytes)
            .map(|()| bytes.len())
            .map_err(|e| io_error(format!("tunnel send: {e:?}")));
        (res, buf)
    }

    pub fn peer_addr(&self) -> std::io::Result<SocketAddr> {
        Ok(self.peer)
    }
}

impl AsyncRead for TcpStream {
    fn read<B: IoBufMut>(&self, buf: B) -> impl std::future::Future<Output = BufResult<usize, B>> {
        TcpStream::read(self, buf)
    }
}

impl AsyncWrite for TcpStream {
    fn write<B: IoBuf>(&self, buf: B) -> impl std::future::Future<Output = BufResult<usize, B>> {
        TcpStream::write(self, buf)
    }
}
