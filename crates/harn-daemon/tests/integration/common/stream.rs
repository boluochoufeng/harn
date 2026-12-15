//! Unbounded channel adapter implementing [`futures_core::Stream`] for fake agent drivers.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use harn_agent::{DriverError, DriverEvent};
use tokio::sync::mpsc;

pub(crate) struct MpscEventStream {
    pub(crate) rx: mpsc::UnboundedReceiver<Result<DriverEvent, DriverError>>,
}

impl Stream for MpscEventStream {
    type Item = Result<DriverEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}
