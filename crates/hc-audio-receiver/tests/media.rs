use hc_audio_receiver::media::{Encoding, Media};

fn packets(ts: &[u8]) -> Vec<u8> {
    let mut bytes = vec![];
    assert!(ts.len().is_multiple_of(188));
    for (i, payload) in ts.chunks(188 * 7).enumerate() {
        bytes.extend([b'$', 0]);
        bytes.extend(((12 + payload.len()) as u16).to_be_bytes());
        bytes.extend([0x80, 0xa1]);
        bytes.extend((i as u16).wrapping_sub(1).to_be_bytes());
        bytes.extend([0; 8]);
        bytes.extend(payload);
    }
    bytes
}

fn ts_packet(counter: u8) -> [u8; 188] {
    let mut ts = [0xff; 188];
    ts[..4].copy_from_slice(&[0x47, 0x41, 0, 0x10 | counter]);
    // audio PES followed by one synthetic ADTS header and a marker byte
    ts[4..21].copy_from_slice(&[
        0, 0, 1, 0xc0, 0, 11, 0x80, 0, 0, 0xff, 0xf1, 0x4c, 0x80, 1, 0x1f, 0xfc, 42,
    ]);
    ts
}

#[test]
fn fragmented_interleaving_duplicate_loss_and_sequence_wrap() {
    let mut pipeline = Media::default();
    let mut bytes = Vec::new();
    for (seq, cc) in [(65535u16, 0), (0, 1), (0, 1), (3, 4)] {
        let mut f = packets(&ts_packet(cc));
        f[6..8].copy_from_slice(&seq.to_be_bytes());
        bytes.extend(f);
    }
    let mut frames = 0;
    for byte in bytes {
        pipeline
            .push(&[byte], |kind, unit| {
                assert_eq!(kind, Encoding::Adts);
                assert_eq!((unit.len(), unit[7]), (8, 42));
                frames += 1;
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(frames, 3);
    assert_eq!(pipeline.counters().missing, 2);
}

#[test]
fn rejects_non_transport_payload_and_truncated_extensions() {
    for offset in [0, 1, 4, 5, 16] {
        let mut packet = packets(&ts_packet(0));
        packet[offset] = 0xff;
        assert!(Media::default().push(&packet, |_, _| panic!()).is_err());
    }
}

#[cfg(windows)]
#[test]

fn generated_transport_to_native_pcm() {
    use hc_audio_receiver::render::Pipeline;
    for (ts, expected) in [
        (include_bytes!("fixtures/silence.mpegts").as_slice(), false),
        (include_bytes!("fixtures/noise.mpegts").as_slice(), true),
    ] {
        let mut pipeline = Pipeline::default();
        for part in packets(ts).chunks(79) {
            pipeline
                .decode(part, |pcm| {
                    assert_eq!(pcm.len(), 4096);
                    Ok(())
                })
                .unwrap();
        }
        let a = pipeline.activity();
        eprintln!("{:?} {a:?}", pipeline.counters());
        assert!(a.decoded_samples > 12000);
        assert_eq!(a.peak > 64, expected);
        assert_eq!(a.rendered_samples, 0);
    }
}
