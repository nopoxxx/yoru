use flate2::read::ZlibDecoder;
use std::io::Read;

/// Decodes a Blizzard BLTE container into raw uncompressed bytes.
/// Supports multi-chunk (header_size > 0) and single-chunk (header_size == 0) BLTE streams,
/// with mode `N` (raw), `Z` (zlib), and `F` (nested BLTE frame).
pub fn decode_blte(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 8 || &data[0..4] != b"BLTE" {
        // Not BLTE-wrapped (some tiny files or raw configs); return as-is.
        return Ok(data.to_vec());
    }

    let header_size = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
    if header_size == 0 {
        // Single-chunk BLTE starting immediately at offset 8
        return decode_chunk(&data[8..], None);
    }

    if data.len() < header_size || header_size < 12 {
        return Err(format!(
            "BLTE truncated header: len={} header_size={}",
            data.len(),
            header_size
        ));
    }

    let flags = data[8];
    if flags != 0x0F {
        return Err(format!("Unsupported BLTE flags: 0x{flags:02x}"));
    }
    let chunk_count = ((data[9] as usize) << 16) | ((data[10] as usize) << 8) | (data[11] as usize);
    let table_end = 12 + chunk_count * 24;
    if table_end > data.len() {
        return Err(format!(
            "BLTE chunk table overflow: chunks={chunk_count}, len={}",
            data.len()
        ));
    }

    let mut total_decomp: usize = 0;
    let mut chunks = Vec::with_capacity(chunk_count);
    for i in 0..chunk_count {
        let off = 12 + i * 24;
        let comp_size =
            u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]) as usize;
        let decomp_size = u32::from_be_bytes([
            data[off + 4],
            data[off + 5],
            data[off + 6],
            data[off + 7],
        ]) as usize;
        total_decomp = total_decomp.saturating_add(decomp_size);
        chunks.push((comp_size, decomp_size));
    }

    let mut out = Vec::with_capacity(total_decomp.min(256 * 1024 * 1024));
    let mut cursor = header_size;
    for (comp_size, decomp_size) in chunks {
        if cursor + comp_size > data.len() {
            return Err(format!(
                "BLTE chunk out of bounds: cursor={cursor} comp={comp_size} len={}",
                data.len()
            ));
        }
        let chunk_bytes = &data[cursor..cursor + comp_size];
        cursor += comp_size;
        let decoded = decode_chunk(chunk_bytes, Some(decomp_size))?;
        out.extend_from_slice(&decoded);
    }

    Ok(out)
}

fn decode_chunk(chunk: &[u8], expected_decomp: Option<usize>) -> Result<Vec<u8>, String> {
    if chunk.is_empty() {
        return Ok(Vec::new());
    }
    let mode = chunk[0];
    let payload = &chunk[1..];
    match mode {
        b'N' => Ok(payload.to_vec()),
        b'Z' => {
            let mut decoder = ZlibDecoder::new(payload);
            let mut buf = Vec::with_capacity(expected_decomp.unwrap_or(payload.len() * 2));
            decoder
                .read_to_end(&mut buf)
                .map_err(|e| format!("BLTE zlib decode error: {e}"))?;
            Ok(buf)
        }
        b'F' => decode_blte(payload),
        b'E' => Err("BLTE encrypted chunk (mode 'E') requires TACT encryption key".to_string()),
        other => Err(format!("Unsupported BLTE chunk mode: 0x{other:02x}")),
    }
}
