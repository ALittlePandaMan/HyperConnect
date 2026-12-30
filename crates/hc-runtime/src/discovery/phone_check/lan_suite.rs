//! Manual, pinned-phone LAN regression. Neither a file picker nor a general
//! auto-accept receiver. The tag selects synthetic content, never a path.
use super::{Cancel, MiShare, TransferEvent, TransferTask, error_kind};
use mi_lan::features::mishare::{FileInfo, TransferSummary};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

type Manifest = BTreeMap<String, (u64, [u8; 32])>;
const MIB: usize = 1 << 20;

// Some Android file managers exclude .bin from indexed searches. Store a
// single non-executable payload in a standard ZIP, exactly 1 GiB on disk.
fn archive(path: &Path, tag: &str, size: usize) -> std::io::Result<[u8; 32]> {
    let entry = "sample.dat";
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::default());
    let mut empty = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    empty.start_file(entry, options)?;
    let overhead = empty.finish()?.into_inner().len();
    let mut output = zip::ZipWriter::new(File::create_new(path)?);
    output.start_file(entry, options)?;
    let mut state = tag.parse::<u64>().unwrap() + 1;
    let mut block = vec![0; MIB];
    let mut left = size.checked_sub(overhead).unwrap();
    while left > 0 {
        for word in block.as_chunks_mut::<8>().0 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            *word = state.to_le_bytes();
        }
        let n = left.min(block.len());
        output.write_all(&block[..n])?;
        left -= n;
    }
    drop(output.finish()?);
    let mut input = File::open(path)?;
    assert_eq!(input.metadata()?.len(), size as u64);
    let mut hash = Sha256::new();
    std::io::copy(&mut input, &mut hash)?;
    Ok(hash.finalize().into())
}

fn generate(dir: &Path, tag: &str, case: &str) -> std::io::Result<(Manifest, Vec<Vec<String>>)> {
    let mut manifest = Manifest::new();
    let mut jobs = Vec::new();
    let mut add = |name: String, bytes: &[u8]| -> std::io::Result<String> {
        File::create_new(dir.join(&name))?.write_all(bytes)?;
        manifest.insert(
            name.clone(),
            (bytes.len() as u64, Sha256::digest(bytes).into()),
        );
        Ok(name)
    };
    if matches!(case, "all" | "repeat") {
        for i in 1..=3 {
            jobs.push(vec![add(
                format!("HCW{tag}-S{i}.txt"),
                format!("Wireless {tag} {i}\r\n").as_bytes(),
            )?]);
        }
    }
    if matches!(case, "all" | "batch") {
        let mut batch = vec![];
        for i in 1..=100 {
            let suffix = match i {
                1 => "-中文",
                2 => "-🌐",
                _ => "",
            };
            let data = format!("Batch {tag} {i}\r\n").repeat(i);
            batch.push(add(
                format!("HCW{tag}-B{i:03}{suffix}.txt"),
                data.as_bytes(),
            )?);
        }
        jobs.push(batch);
    }
    if case == "zip" {
        let name = format!("HCW{tag}-1GiB.zip");
        let digest = archive(&dir.join(&name), tag, 1 << 30)?;
        manifest.insert(name.clone(), (1 << 30, digest));
        jobs.push(vec![name]);
    } else if matches!(case, "all" | "large") {
        let name = format!("HCW{tag}-1GiB.bin");
        let mut file = File::create_new(dir.join(&name))?;
        let mut buffer = vec![0; MIB];
        let mut digest = Sha256::new();
        let mut state = tag.parse::<u64>().unwrap() + 1;
        for _ in 0..1024 {
            for word in buffer.as_chunks_mut::<8>().0 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                *word = state.to_le_bytes();
            }
            file.write_all(&buffer)?;
            digest.update(&buffer);
        }
        manifest.insert(name.clone(), (1 << 30, digest.finalize().into()));
        jobs.push(vec![name]);
    }
    Ok((manifest, jobs))
}

fn allowed(files: &[FileInfo], remaining: &Manifest) -> bool {
    let mut seen = BTreeSet::new();
    !files.is_empty()
        && files.len() <= remaining.len()
        && files.iter().all(|f| {
            seen.insert(&f.name)
                && remaining
                    .get(&f.name)
                    .is_some_and(|(size, _)| *size == f.size)
        })
}

fn verify(path: &Path, expected: &(u64, [u8; 32])) -> std::io::Result<bool> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() != expected.0 {
        return Ok(false);
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; MIB];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(<[u8; 32]>::from(hash.finalize()) == expected.1)
}

async fn wait(task: TransferTask, direction: &str) -> Option<TransferSummary> {
    let guard = Cancel(task);
    let mut progress = guard.0.subscribe();
    let stop = tokio::time::sleep(Duration::from_secs(720));
    let result = guard.0.wait();
    tokio::pin!(result, stop);
    let mut start = None;
    let mut last = Instant::now();
    loop {
        tokio::select! {
            biased;
            r = &mut result => match r {
                Ok(summary) => {
                    let elapsed = start.map_or(Duration::ZERO, |t: Instant| t.elapsed());
                    println!("lan {direction} completed={} bytes={} offer_to_receipt_ms={}", summary.files.len(), summary.bytes, elapsed.as_millis());
                    return Some(summary)
                },
                Err(e) => {
                    println!("lan {direction} failed={}", error_kind(&e));
                    if let Some((_,detail))=e.to_string().split_once("MiExpress inbound frame bytes=")
                        && let Some(n)=detail.split(':').next().and_then(|v|v.parse::<usize>().ok()) {
                        println!("lan frame_length={n}");
                    }
                    return None
                }
            },
            _ = &mut stop => {println!("lan {direction} timed_out"); return None},
            Ok(event) = progress.recv() => match event {
                TransferEvent::Offer(_) => { start = Some(Instant::now()); last=Instant::now(); },
                TransferEvent::Progress{transferred,total,..} if last.elapsed() >= Duration::from_secs(4) => {
                    println!("lan {direction} progress={transferred}/{total}");
                    last = Instant::now();
                },
                _=>{}
            }
        }
    }
}

pub(crate) async fn run(session: &mi_lan::Session) -> bool {
    let tag = std::env::var("HC_TEST_TAG").unwrap();
    assert!(tag.len() == 8 && tag.bytes().all(|b| b.is_ascii_digit()));
    let case = std::env::var("HC_LAN_CASE").unwrap();
    assert!(matches!(
        case.as_str(),
        "all" | "large" | "batch" | "repeat" | "zip"
    ));
    let receive_only = match std::env::var("HC_LAN_MODE").as_deref() {
        Ok("roundtrip") => false,
        Ok("receive-only") => true,
        _ => panic!("explicit LAN mode required"),
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/interoperability");
    std::fs::create_dir_all(&root).unwrap();
    let tmp = tempfile::tempdir_in(root).unwrap();
    let dir = tmp.path().to_owned();
    println!("lan verified=true fixture=HCW{tag} suite={case} receive_only={receive_only}");
    let (mut remaining, jobs) = tokio::task::spawn_blocking(move || generate(&dir, &tag, &case))
        .await
        .unwrap()
        .unwrap();
    let dest = tmp.path().join("received");
    std::fs::create_dir(&dest).unwrap();
    let client = MiShare::new(session.clone(), crate::computer_name());
    let count = remaining.len();
    let mut sent = 0;
    let mut failed = 0;
    loop {
        let expected = remaining.clone();
        let listener = Cancel(client.receive_files_with_confirm(
            dest.clone(),
            true,
            Some(Arc::new(move |files| {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let accept = allowed(files, &expected);
                println!("lan incoming_matches={accept} count={}", files.len());
                let _ = tx.send(accept);
                rx
            })),
        ));
        if !receive_only && sent == 0 {
            for names in &jobs {
                let bytes: u64 = names.iter().map(|k| remaining[k].0).sum();
                let paths = names.iter().map(|k| tmp.path().join(k)).collect();
                println!(
                    "lan send job={} count={} bytes={bytes}",
                    sent + 1,
                    names.len()
                );
                let Some(summary) = wait(client.send_files(paths), "out").await else {
                    return false;
                };
                if summary.bytes != bytes
                    || summary.files.len() != names.len()
                    || !summary
                        .files
                        .iter()
                        .zip(names)
                        .all(|(f, k)| f.info.name == *k && f.info.size == remaining[k].0)
                {
                    return false;
                }
                sent += 1;
            }
        }
        println!(
            "lan ready_to_return remaining={} sent_jobs={sent}",
            remaining.len()
        );
        let Some(summary) = wait(listener.0.clone(), "in").await else {
            failed += 1;
            if failed >= 3
                || session.is_closed()
                || !std::fs::read_dir(&dest).is_ok_and(|mut it| it.next().is_none())
            {
                return false;
            }
            println!("lan rx_rearmed");
            continue;
        };
        let mut verified_bytes = 0;
        for f in summary.files {
            let Some(check) = remaining.remove(&f.info.name) else {
                return false;
            };
            if f.path != dest.join(&f.info.name)
                || !tokio::task::spawn_blocking(move || verify(&f.path, &check))
                    .await
                    .unwrap()
                    .unwrap()
            {
                println!("lan file_verification_failed");
                return false;
            }
            verified_bytes += check.0;
        }
        if verified_bytes != summary.bytes || verified_bytes == 0 {
            return false;
        }
        println!(
            "lan verified_total={count_done}/{count} sha256_ok=true",
            count_done = count - remaining.len()
        );
        if remaining.is_empty() {
            return true;
        }
    }
}

#[test]
fn archive_has_exact_size_and_can_be_regenerated_for_return_only() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.zip");
    let b = tmp.path().join("b.zip");
    let digest = archive(&a, "12345678", MIB).unwrap();
    assert_eq!(archive(&b, "12345678", MIB).unwrap(), digest);
    assert!(verify(&a, &(MIB as u64, digest)).unwrap());
    let mut zip = zip::ZipArchive::new(File::open(a).unwrap()).unwrap();
    assert_eq!(zip.len(), 1);
    let mut payload = zip.by_name("sample.dat").unwrap();
    assert_eq!(
        std::io::copy(&mut payload, &mut std::io::sink()).unwrap(),
        payload.size()
    );
}

#[test]
fn generated_batch_checks_names_sizes_duplicates_and_data() {
    let tmp = tempfile::tempdir().unwrap();
    let (files, jobs) = generate(tmp.path(), "12345678", "batch").unwrap();
    assert_eq!(jobs[0].len(), 100);
    let mut offer: Vec<_> = files
        .iter()
        .map(|(name, (size, _))| FileInfo {
            name: name.clone(),
            size: *size,
            hash: String::new(),
            id: String::new(),
            mime_type: String::new(),
        })
        .collect();
    offer.reverse();
    assert!(allowed(&offer, &files));
    assert!(!allowed(&[], &files));
    assert!(!allowed(&[offer[0].clone(), offer[0].clone()], &files));
    offer[0].size += 1;
    assert!(!allowed(&offer, &files));
    offer[0].size -= 1;
    offer[0].name.insert_str(0, "../");
    assert!(!allowed(&offer, &files));
    let k = &jobs[0][0];
    let path = tmp.path().join(k);
    assert!(verify(&path, &files[k]).unwrap());
    std::fs::write(&path, vec![0; files[k].0 as usize]).unwrap();
    assert!(!verify(&path, &files[k]).unwrap());
}
