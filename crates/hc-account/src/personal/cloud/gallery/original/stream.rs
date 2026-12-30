//! Seekable video reads. The decoder only sees verified bytes. Signed URLs
//! and the media client stay on the account worker.
use super::*;
use std::{
    collections::VecDeque,
    io::{Read, Seek, SeekFrom},
    sync::mpsc,
    time::Duration,
};
use tokio::sync::{mpsc as queue, watch};

const MAX_CHUNK: u64 = 8 * 1024 * 1024;
const MAX_VIDEO_BLOCKS: usize = 4096;
const MAX_READ: usize = 8 * 1024 * 1024;

struct Request {
    offset: u64,
    count: usize,
    reply: mpsc::SyncSender<Option<Vec<u8>>>,
}

pub struct GalleryVideo {
    pub size: u64,
    pub mime: &'static str,
    requests: queue::Sender<Request>,
    task: tokio::task::AbortHandle,
}

impl Drop for GalleryVideo {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl GalleryVideo {
    pub fn cancel(&self) {
        self.task.abort();
    }
    /// Only called on a media thread, never on the UI or network runtime.
    pub fn read_at(&self, offset: u64, count: usize) -> Option<Vec<u8>> {
        if offset >= self.size || count == 0 {
            return Some(Vec::new());
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.requests
            .try_send(Request {
                offset,
                count: count.min(MAX_READ),
                reply,
            })
            .ok()?;
        response.recv_timeout(Duration::from_secs(45)).ok()?
    }
}

struct Chunks {
    blocks: Vec<Block>,
    offsets: Vec<u64>,
    // One current block, the header and a small seek window. No disk cache.
    cache: VecDeque<(usize, Vec<u8>)>,
    media: Client,
}

impl Chunks {
    async fn block(&mut self, index: usize) -> Result<&[u8], Error> {
        if let Some(pos) = self.cache.iter().position(|(id, _)| *id == index) {
            let cached = self.cache.remove(pos).unwrap();
            self.cache.push_front(cached);
        } else {
            let block = self.blocks.get(index).ok_or(Error::Metadata)?;
            let mut error = Error::Metadata;
            for url in block
                .url
                .iter()
                .chain(&block.urls)
                .filter_map(|u| media_url(u))
                .take(3)
            {
                match download_chunk(&self.media, url, block).await {
                    Ok(bytes) => {
                        self.cache.push_front((index, bytes));
                        self.cache.truncate(4);
                        return Ok(&self.cache[0].1);
                    }
                    Err(e) => error = e,
                }
            }
            return Err(error);
        }
        Ok(&self.cache[0].1)
    }

    async fn read(&mut self, mut offset: u64, count: usize) -> Option<Vec<u8>> {
        let mut result = Vec::with_capacity(count);
        while result.len() < count {
            let index = self
                .offsets
                .partition_point(|start| *start <= offset)
                .checked_sub(1)?;
            if index >= self.blocks.len() {
                break;
            }
            let from = (offset - self.offsets[index]) as usize;
            let chunk = self.block(index).await.ok()?.get(from..)?;
            let len = (count - result.len()).min(chunk.len());
            if len == 0 {
                return None;
            }
            result.extend_from_slice(&chunk[..len]);
            offset += len as u64;
        }
        Some(result)
    }
}

async fn download_chunk(
    media: &Client,
    url: reqwest::Url,
    block: &Block,
) -> Result<Vec<u8>, Error> {
    let mut response = media
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| Error::Service(Failure::Network))?;
    if response.status() != StatusCode::OK
        || response.content_length().is_some_and(|s| s != block.size)
    {
        return Err(Error::Service(Failure::CloudUnavailable));
    }
    let mut bytes = Vec::with_capacity(block.size as usize);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Error::Service(Failure::Network))?
    {
        if bytes.len() + chunk.len() > block.size as usize {
            return Err(Error::Integrity);
        }
        bytes.extend_from_slice(&chunk);
    }
    let expected = block.sha1.as_deref().ok_or(Error::Integrity)?;
    if bytes.len() as u64 != block.size
        || !format!("{:x}", Sha1::digest(&bytes)).eq_ignore_ascii_case(expected)
    {
        return Err(Error::Integrity);
    }
    Ok(bytes)
}

enum Source {
    Stream(Chunks),
    Complete(NamedTempFile),
}

impl Source {
    async fn read(&mut self, offset: u64, count: usize) -> Option<Vec<u8>> {
        match self {
            Self::Stream(data) => data.read(offset, count).await,
            Self::Complete(file) => {
                let mut file = file.reopen().ok()?;
                tokio::task::spawn_blocking(move || {
                    file.seek(SeekFrom::Start(offset)).ok()?;
                    let mut buf = Vec::with_capacity(count);
                    file.take(count as u64).read_to_end(&mut buf).ok()?;
                    Some(buf)
                })
                .await
                .ok()?
            }
        }
    }
}

pub(in crate::personal::cloud::gallery) async fn prepare(
    scope: &SessionClient,
    transport: &Transport,
    media: &Client,
    info: Original<'_>,
    mut stop: watch::Receiver<bool>,
) -> Result<GalleryVideo, Error> {
    if !info.video {
        return Err(Error::Format);
    }
    let mime = match info
        .name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "mov" => "video/quicktime",
        "3gp" => "video/3gpp",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        _ => "video/mp4",
    };
    let blocks = manifest(scope, transport, &info, MAX_VIDEO_BLOCKS).await?;
    let mut source = if blocks
        .iter()
        .all(|b| b.size <= MAX_CHUNK && b.sha1.as_deref().is_some_and(valid_checksum))
    {
        let mut offsets = Vec::with_capacity(blocks.len() + 1);
        offsets.push(0);
        for block in &blocks {
            offsets.push(offsets.last().unwrap() + block.size);
        }
        let mut chunks = Chunks {
            blocks,
            offsets,
            cache: VecDeque::new(),
            media: media.clone(),
        };
        let header = chunks.read(0, 32).await.ok_or(Error::Integrity)?;
        verified_video_name(&info.name, &header)?;
        Source::Stream(chunks)
    } else {
        // Some older manifests provide only a whole-file checksum.
        if info.bytes > MAX_FILE {
            return Err(Error::Metadata);
        }
        Source::Complete(receive(scope, transport, media, &info, None).await?.0)
    };
    scope.verify_privacy(transport).await?;
    let (requests, mut rx) = queue::channel::<Request>(16);
    let task = tokio::spawn(async move {
        tokio::select! {
            _ = stop.changed() => {},
            _ = async {
                while let Some(job)=rx.recv().await {
                    let result=source.read(job.offset,job.count).await;
                    let _=job.reply.send(result);
                }
            } => {}
        }
    })
    .abort_handle();
    Ok(GalleryVideo {
        size: info.bytes,
        mime,
        requests,
        task,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn nonsequential_and_cross_block_reads_are_bounded_by_eof() {
        let mut data = Chunks {
            blocks: (0..2)
                .map(|_| Block {
                    size: 4,
                    sha1: None,
                    encrypted_checksum: None,
                    url: None,
                    urls: Vec::new(),
                })
                .collect(),
            offsets: vec![0, 4, 8],
            cache: VecDeque::from([(0, b"abcd".to_vec()), (1, b"efgh".to_vec())]),
            media: Client::new(),
        };
        assert_eq!(data.read(6, 10).await.unwrap(), b"gh");
        assert_eq!(data.read(2, 4).await.unwrap(), b"cdef");
        assert_eq!(data.read(4, 1).await.unwrap(), b"e");
        assert!(data.read(8, 3).await.unwrap().is_empty());
    }
}
