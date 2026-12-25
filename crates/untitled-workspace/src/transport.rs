use std::io::{Error, ErrorKind, Result};

use futures::{SinkExt, StreamExt, sink::unfold, stream};
use rmcp::{
    service::{RxJsonRpcMessage, ServiceRole, TxJsonRpcMessage},
    transport::{Transport, sink_stream::SinkStreamTransport},
};
use serde_json::{from_slice, to_writer};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
    split,
};
use tokio_util::sync::CancellationToken;

pub(super) const MAX_FRAME: usize = 16 * 1024 * 1024;
pub(super) const CHUNK: usize = 4 * 1024 * 1024;
pub(super) const MAX_MESSAGE: usize = 128 * 1024 * 1024;

// Keep room for a Base64 history page, not a whole manuscript, on idle connections.
fn recycle(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.capacity() > 512 * 1024 {
        return Vec::new();
    }
    bytes.clear();
    bytes
}

// Small calls remain newline-delimited JSON. A large call starts with !<byte count>
// and carries fixed-size binary chunks, each terminated by LF. Only dispatch the
// whole message; individual chunks can end in the middle of a UTF-8 sequence.
pub(super) async fn read_message(
    input: &mut (impl AsyncBufRead + Unpin),
    bytes: &mut Vec<u8>,
) -> Result<()> {
    (&mut *input).take(MAX_FRAME as u64).read_until(b'\n', bytes).await?;
    if bytes.pop() != Some(b'\n') {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    if let Some(header) = bytes.strip_prefix(b"!") {
        let len = std::str::from_utf8(header)
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|n| (MAX_FRAME..=MAX_MESSAGE).contains(n))
            .ok_or(ErrorKind::InvalidData)?;
        bytes.clear();
        while bytes.len() < len {
            let start = bytes.len();
            bytes.resize((start + CHUNK).min(len), 0);
            input.read_exact(&mut bytes[start..]).await?;
            if input.read_u8().await? != b'\n' {
                return Err(ErrorKind::InvalidData.into());
            }
        }
    }
    Ok(())
}

// A tailnet address may change owners while a call is in flight. Check each
// complete message before dispatch and again before releasing a response.
pub(super) fn transport<R: ServiceRole, F: Future<Output = Result<()>> + Send + 'static>(
    socket: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    check: impl Fn() -> F + Clone + Send + 'static,
) -> impl Transport<R, Error = Error> {
    let (read, write) = split(socket);
    let input = BufReader::new(read);
    let verify = check.clone();
    let stream = stream::unfold((input, Vec::new()), move |(mut input, mut bytes)| {
        let verify = verify.clone();
        async move {
            read_message(&mut input, &mut bytes).await.ok()?;
            verify().await.ok()?;
            let message: RxJsonRpcMessage<R> = from_slice(&bytes).ok()?;
            Some((message, (input, recycle(bytes))))
        }
    });
    // rmcp can keep reading after a failed response write. End the session
    // instead of leaving the caller waiting or accepting another request.
    let stop = CancellationToken::new();
    let stream = stream.take_until(stop.clone().cancelled_owned());
    let sink =
        unfold((write, Vec::new()), move |(mut write, mut bytes), message: TxJsonRpcMessage<R>| {
            let check = check.clone();
            async move {
                to_writer(&mut bytes, &message)?;
                if bytes.len() > MAX_MESSAGE {
                    return Err(Error::new(ErrorKind::InvalidInput, "MCP message too large"));
                }
                if bytes.len() >= MAX_FRAME {
                    check().await?;
                    write.write_all(format!("!{}\n", bytes.len()).as_bytes()).await?;
                }
                for part in bytes.chunks(if bytes.len() >= MAX_FRAME { CHUNK } else { MAX_FRAME }) {
                    check().await?;
                    write.write_all(part).await?;
                    write.write_all(b"\n").await?;
                }
                write.flush().await?;
                Ok((write, recycle(bytes)))
            }
        })
        .sink_map_err(move |error: Error| {
            stop.cancel();
            error
        });
    SinkStreamTransport::new(Box::pin(sink), Box::pin(stream))
}
