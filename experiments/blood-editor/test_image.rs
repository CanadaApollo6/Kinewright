pub(crate) fn encode_png(
    width: u32,
    height: u32,
    mut pixel: impl FnMut(u32, u32) -> [u8; 4],
) -> Vec<u8> {
    let mut rows = Vec::new();
    for y in 0..height {
        rows.push(0);
        for x in 0..width {
            rows.extend(pixel(x, y));
        }
    }
    let mut data = vec![0x78, 0x01];
    for (index, chunk) in rows.chunks(65_535).enumerate() {
        let last = (index + 1) * 65_535 >= rows.len();
        let length = u16::try_from(chunk.len()).unwrap();
        data.push(u8::from(last));
        data.extend(length.to_le_bytes());
        data.extend((!length).to_le_bytes());
        data.extend(chunk);
    }
    let (low, high) = rows.iter().fold((1_u32, 0_u32), |(low, high), &byte| {
        let low = (low + u32::from(byte)) % 65_521;
        (low, (high + low) % 65_521)
    });
    data.extend((high << 16 | low).to_be_bytes());
    let mut header = [width, height].map(u32::to_be_bytes).concat();
    header.extend([8, 6, 0, 0, 0]);
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, body) in [(b"IHDR", header), (b"IDAT", data), (b"IEND", Vec::new())] {
        file.extend(u32::try_from(body.len()).unwrap().to_be_bytes());
        let chunk = [&kind[..], &body].concat();
        let crc = !chunk.iter().fold(u32::MAX, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (0xEDB8_8320 * (crc & 1))
            })
        });
        file.extend(chunk);
        file.extend(crc.to_be_bytes());
    }
    file
}
