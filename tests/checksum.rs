use xarxa::wire::checksum;

fn reference(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    for pair in data.chunks(2) {
        sum += u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]));
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum as u16
}

#[test]
fn checksum_matches_network_order_words() {
    let mut frame = vec![0xff; 150_009];
    for constant in [true, false] {
        if !constant {
            for (i, byte) in frame.iter_mut().enumerate() {
                *byte = (i.wrapping_mul(73) ^ (i >> 5)) as u8;
            }
        }
        for start in 0..8 {
            for len in (0..80).chain([1459, 1460, 1500, 65_535, 150_001]) {
                let data = &frame[start..start + len];
                assert_eq!(checksum::data(data), reference(data), "offset {start}, length {len}");
            }
        }
    }
}
