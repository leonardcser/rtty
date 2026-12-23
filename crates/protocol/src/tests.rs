use super::*;

#[test]
fn input_preserves_binary_and_paste_bytes() {
    let event = Event::Input((0..=255).collect());
    assert_eq!(decode::<Event>(&encode(&event).unwrap()).unwrap(), event);
}

#[test]
fn native_output_preserves_postcard_wire_format() {
    let data: Vec<u8> = (0..=255).cycle().take(16384).collect();
    let mut bytes = vec![0]; // Output variant
    bytes.extend(encode(&data).unwrap());
    assert_eq!(encode(&Reply::Output(data.clone())).unwrap(), bytes);
    let Reply::Output(output) = decode(&bytes).unwrap() else {
        panic!()
    };
    assert_eq!(output, data);
}

#[test]
fn native_compression_is_optional_bounded_and_binary_safe() {
    let bytes: Vec<u8> = (0..=255).cycle().take(MAX_BLOCK).collect();
    assert!(matches!(
        Encoder::Raw.output(bytes.clone()).unwrap(),
        Reply::Output(_)
    ));
    for codec in [Codec::Lz4, Codec::Zstd] {
        let mut encoder = codec.encoder().unwrap();
        let mut decoder = codec.decoder().unwrap();
        for literal in [vec![0; 191], (0..=255).collect(), vec![0; MAX_BLOCK + 1]] {
            assert!(matches!(encoder.output(literal).unwrap(), Reply::Output(_)));
        }
        for block in [bytes.clone(), vec![0; 192]] {
            let encoded = encode(&encoder.output(block.clone()).unwrap()).unwrap();
            assert!(encoded.len() < block.len() / 2);
            let decoded = decoder.decode(decode(&encoded).unwrap()).unwrap();
            assert!(matches!(decoded, Reply::Output(data) if data == block));
            assert_eq!(encoded[0], 3); // Compressed variant on the wire
            let Reply::Compressed { payload, raw_len } = decode(&encoded).unwrap() else {
                panic!()
            };
            let truncated = Reply::Compressed {
                raw_len,
                payload: payload[..payload.len() - 1].to_vec(),
            };
            assert!(decoder.decode(truncated).is_err());
            for raw_len in [0, block.len() as u32 - 1, block.len() as u32 + 1, u32::MAX] {
                let reply = Reply::Compressed {
                    raw_len,
                    payload: payload.clone(),
                };
                assert!(decoder.decode(reply).is_err());
            }
            for other in [Codec::Raw, Codec::Lz4, Codec::Zstd] {
                if other != codec {
                    let mut wrong = other.decoder().unwrap();
                    assert!(wrong.decode(decode(&encoded).unwrap()).is_err());
                }
            }
        }
    }
}

#[test]
fn native_zstd_requires_one_independent_frame_per_block() {
    let first = zstd::bulk::compress(&[42; 512], 1).unwrap();
    let second = zstd::bulk::compress(&[99; 512], 1).unwrap();
    let joined = Reply::Compressed {
        raw_len: 1024,
        payload: [first, second.clone()].concat(),
    };
    let mut decoder = Codec::Zstd.decoder().unwrap();
    assert!(decoder.decode(joined).is_err());
    let next = Reply::Compressed {
        raw_len: 512,
        payload: second,
    };
    assert!(matches!(decoder.decode(next).unwrap(), Reply::Output(data) if data == [99; 512]));
}

#[test]
fn history_shrinks_repeated_redraws_and_survives_any_block() {
    let mut encoder = Codec::ZstdHistory.encoder().unwrap();
    let mut decoder = Codec::ZstdHistory.decoder().unwrap();
    let mut seed = 1u32;
    let mut noise = |n: usize| -> Vec<u8> {
        std::iter::repeat_with(|| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .take(n)
        .collect()
    };
    let redraw = noise(600);
    let mut sizes = vec![];
    // Blocks too small or too large to compress may come at any point.
    for block in [
        redraw.clone(),
        b"x".to_vec(),
        redraw.clone(),
        noise(MAX_BLOCK),
        noise(MAX_BLOCK + 1),
        noise(24),
        redraw,
    ] {
        let encoded = encode(&encoder.output(block.clone()).unwrap()).unwrap();
        sizes.push(encoded.len());
        let decoded = decoder.decode(decode(&encoded).unwrap()).unwrap();
        assert!(matches!(decoded, Reply::Output(data) if data == block));
    }
    assert!(
        sizes[0] > 600 && sizes[2] < 60 && sizes[6] < 60,
        "{sizes:?}"
    );
}

#[test]
fn history_rejects_blocks_that_do_not_match_their_size() {
    let block = b"\x1b[1mhello".repeat(40);
    for (change, truncate) in [(-1, false), (1, false), (0, true)] {
        let mut encoder = Codec::ZstdHistory.encoder().unwrap();
        let Reply::Compressed {
            raw_len,
            mut payload,
        } = encoder.output(block.clone()).unwrap()
        else {
            panic!()
        };
        if truncate {
            payload.pop();
        }
        let reply = Reply::Compressed {
            raw_len: raw_len.wrapping_add_signed(change),
            payload,
        };
        let mut decoder = Codec::ZstdHistory.decoder().unwrap();
        assert!(decoder.decode(reply).is_err());
    }
}

#[test]
fn decoding_requires_exactly_one_message() {
    let mut buf = encode(&Event::Ack(177)).unwrap();
    for n in 0..buf.len() {
        assert!(decode::<Event>(&buf[..n]).is_err());
    }
    buf.push(0);
    assert!(decode::<Event>(&buf).is_err());
}

#[test]
fn terminal_bounds_cover_width_height_and_area() {
    for (cols, rows) in [(0, 1), (80, 0), (513, 1), (1, 257), (512, 129)] {
        assert!(Size::new(cols, rows).is_err());
    }
    assert!(Size::new(512, 128).is_ok());
}

fn frame(text: &str) -> Frame {
    Frame::new(30, 28, Size::new(80, 24).unwrap(), text.into()).unwrap()
}

#[test]
fn both_compressed_and_literal_frames_round_trip() {
    for codec in [Codec::Lz4, Codec::Zstd] {
        let mut encoder = codec.encoder().unwrap();
        let mut decoder = codec.decoder().unwrap();
        for text in [String::new(), "λ\x1b[0m".into(), "hello world".repeat(5000)] {
            let mut source = frame(&text);
            source.compress(&mut encoder);
            let bytes = encode(&source).unwrap();
            if text.len() > 100 {
                assert!(bytes.len() < text.len() / 10);
            }
            let f = decode::<Frame>(&bytes).unwrap();
            assert_eq!((f.id, f.base), (30, 28));
            let Reply::Frame(decoded) = decoder.decode(Reply::Frame(f)).unwrap() else {
                panic!()
            };
            assert_eq!(decoded.bytes().unwrap(), text.as_bytes());
        }
    }
}

#[test]
fn invalid_lz4_sizes_fail_before_use() {
    let mut f = frame(&"r".repeat(512));
    f.compress(&mut Encoder::Lz4);
    f.raw_len += 1;
    assert!(Decoder::Lz4.decode(Reply::Frame(f.clone())).is_err());
    f.raw_len = u32::MAX;
    assert!(Decoder::Lz4.decode(Reply::Frame(f)).is_err());
}
