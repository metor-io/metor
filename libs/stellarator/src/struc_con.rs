use std::{future::Future, marker::PhantomData, pin::Pin, task::Poll};

use futures_lite::future;

use crate::{
    Error,
    util::{CancelToken, OneshotRx, oneshot},
};

pub trait Joinable<T> {
    fn join(self) -> impl Future<Output = Result<T, Error>> + Send + Sync;
    fn cancel(self) -> impl Future<Output = Result<(), Error>> + Send + Sync;
}

/// What a [`Thread`] runs on: an OS thread, or in the browser (which has
/// none) a task on the page-driven executor.
#[cfg(not(target_family = "wasm"))]
type Handle = std::thread::JoinHandle<()>;
#[cfg(target_family = "wasm")]
type Handle = crate::JoinHandle<()>;

pub struct Thread<T> {
    handle: Handle,
    cancel_token: CancelToken,
    rx: OneshotRx<T>,
}

pub fn thread<T, F>(f: F) -> Thread<T>
where
    T: Send + 'static,
    F: FnOnce(CancelToken) -> T + Send + 'static,
{
    ThreadBuilder::default().thread(f)
}

impl<T: Send + Sync> Joinable<T> for Thread<T> {
    fn join(self) -> impl Future<Output = Result<T, Error>> {
        JoinFuture {
            f: self.rx.wait(),
            phantom_data: PhantomData,
            cancel_token: self.cancel_token,
            handle: Some(self.handle),
        }
    }

    async fn cancel(self) -> Result<(), Error> {
        self.cancel_token.cancel();
        Ok(())
    }
}

#[pin_project::pin_project(PinnedDrop)]
pub struct JoinFuture<T, F> {
    #[pin]
    f: F,
    phantom_data: PhantomData<T>,
    handle: Option<Handle>,
    cancel_token: CancelToken,
}

#[pin_project::pinned_drop]
impl<T, F> PinnedDrop for JoinFuture<T, F> {
    fn drop(self: Pin<&mut Self>) {
        let this = self.project();
        this.cancel_token.cancel();
    }
}

impl<T, F> Future for JoinFuture<T, F>
where
    F: Future<Output = Option<T>>,
{
    type Output = Result<T, Error>;

    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        match this.f.poll(cx) {
            Poll::Ready(res) => {
                #[cfg(not(target_family = "wasm"))]
                let _ = this.handle.take().unwrap().join();
                #[cfg(target_family = "wasm")]
                drop(this.handle.take());
                Poll::Ready(res.ok_or(Error::JoinFailed))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(all(feature = "tokio", not(target_family = "wasm")))]
pub fn tokio<T, F, Fut>(f: F) -> Thread<T>
where
    T: Send + 'static,
    F: FnOnce(CancelToken) -> Fut + Send + 'static,
    Fut: Future<Output = T>,
{
    ThreadBuilder::default().tokio(f)
}

pub fn stellar<T, F, Fut>(f: F) -> Thread<Option<T>>
where
    T: Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = T> + 'static,
{
    ThreadBuilder::default().stellar(f)
}

#[derive(Default)]
pub struct ThreadBuilder {
    cancel_token: Option<CancelToken>,
}

impl ThreadBuilder {
    pub fn cancel_token(mut self, cancel_token: CancelToken) -> Self {
        self.cancel_token = Some(cancel_token);
        self
    }

    pub fn thread<T, F>(self, f: F) -> Thread<T>
    where
        T: Send + 'static,
        F: FnOnce(CancelToken) -> T + Send + 'static,
    {
        let (tx, rx) = oneshot::<T>();
        let cancel_token = self.cancel_token.unwrap_or_default();
        let thread_cancel_token = cancel_token.clone();
        #[cfg(not(target_family = "wasm"))]
        let handle = std::thread::spawn(move || {
            tx.send(f(thread_cancel_token));
        });
        // The browser has no threads: `f` runs as a task, so it must not
        // block — it holds the page's only thread until it returns.
        #[cfg(target_family = "wasm")]
        let handle = crate::spawn(async move {
            tx.send(f(thread_cancel_token));
        });
        Thread {
            handle,
            rx,
            cancel_token,
        }
    }

    pub fn stellar<T, F, Fut>(self, f: F) -> Thread<Option<T>>
    where
        T: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
    {
        let race = |cancel: CancelToken| {
            future::race(async { Some(f().await) }, async move {
                cancel.wait().await;
                None
            })
        };
        #[cfg(not(target_family = "wasm"))]
        return self.thread(move |cancel| crate::run(move || race(cancel)));
        #[cfg(target_family = "wasm")]
        return self.task(race);
    }

    /// The browser's stand-in for a thread running its own executor: a task
    /// on the page-driven one, sharing the page's thread with everything else.
    #[cfg(target_family = "wasm")]
    fn task<T, Fut>(self, f: impl FnOnce(CancelToken) -> Fut) -> Thread<T>
    where
        T: Send + 'static,
        Fut: Future<Output = T> + 'static,
    {
        let (tx, rx) = oneshot::<T>();
        let cancel_token = self.cancel_token.unwrap_or_default();
        let fut = f(cancel_token.clone());
        let handle = crate::spawn(async move {
            tx.send(fut.await);
        });
        Thread {
            handle,
            rx,
            cancel_token,
        }
    }

    pub fn stellar_with_cancel<T, F, Fut>(self, f: F) -> Thread<T>
    where
        T: Send + 'static,
        F: FnOnce(CancelToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        #[cfg(not(target_family = "wasm"))]
        return self.thread(|cancel| crate::run(move || f(cancel)));
        #[cfg(target_family = "wasm")]
        return self.task(f);
    }

    #[cfg(all(feature = "tokio", not(target_family = "wasm")))]
    pub fn tokio<T, F, Fut>(self, f: F) -> Thread<T>
    where
        T: Send + 'static,
        F: FnOnce(CancelToken) -> Fut + Send + 'static,
        Fut: Future<Output = T>,
    {
        self.thread(|cancel| {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(f(cancel))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Cancelling a token-bearing stellar thread joins promptly even when
    /// its future spawned subtasks and parked forever — the executor drops
    /// spawned tasks and pending IO once the raced main future resolves.
    /// The panel's connection system leans on exactly this for disconnect.
    #[test]
    fn cancel_tears_down_parked_stellar_thread() {
        let token = CancelToken::new();
        let thread = ThreadBuilder::default()
            .cancel_token(token.clone())
            .stellar(|| async {
                drop(crate::spawn(async {
                    std::future::pending::<()>().await;
                }));
                std::future::pending::<()>().await
            });
        std::thread::sleep(Duration::from_millis(50));
        token.cancel();
        let start = std::time::Instant::now();
        let _ = thread.handle.join();
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "cancelled stellar thread failed to wind down"
        );
    }
}
