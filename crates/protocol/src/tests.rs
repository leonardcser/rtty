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
        Reply::output(bytes.clone(), false),
        Reply::Output(_)
    ));
    assert!(matches!(
        Reply::output(vec![0; 512], true),
        Reply::Output(_)
    ));
    // Unique four-byte sequences give LZ4 nothing to match.
    let literal: Vec<u8> = (0..1024u16).flat_map(u16::to_le_bytes).collect();
    assert!(matches!(Reply::output(literal, true), Reply::Output(_)));
    let encoded = encode(&Reply::output(bytes.clone(), true)).unwrap();
    assert!(encoded.len() < bytes.len() / 2);
    assert_eq!(
        decode::<Reply>(&encoded).unwrap().into_output().unwrap(),
        bytes
    );
    for raw_len in [0, 100, u32::MAX] {
        let reply = Reply::Compressed {
            raw_len,
            payload: lz4_flex::compress(&[0; 99]),
        };
        assert!(reply.into_output().is_err());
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
    for text in [String::new(), "λ\x1b[0m".into(), "hello world".repeat(5000)] {
        let bytes = encode(&frame(&text)).unwrap();
        if text.len() > 100 {
            assert!(bytes.len() < text.len() / 10);
        }
        let f = decode::<Frame>(&bytes).unwrap();
        assert_eq!((f.id, f.base), (30, 28));
        assert_eq!(f.unpack().unwrap(), text.as_bytes());
    }
}

#[test]
fn invalid_lz4_sizes_fail_before_use() {
    let mut f = frame(&"r".repeat(512));
    f.raw_len += 1;
    assert!(f.clone().unpack().is_err());
    f.raw_len = u32::MAX;
    assert!(f.unpack().is_err());
}
