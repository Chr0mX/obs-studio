//! Feeds the same input to the Rust functions and to the C files they replace.

use libobs_rs::packet::EncoderPacket;
use libobs_rs::{av1, avc, bitstream, crc32, hevc, nal, utf8};
use std::ffi::{c_char, c_int, c_long, c_void};
use std::fmt::Debug;
use std::ptr::{null, null_mut};
use std::time::Instant;

/// libobs's allocator, on top of the C runtime's.
mod bmem {
    use std::cell::Cell;
    use std::ffi::c_void;

    thread_local!(pub static LIVE: Cell<isize> = const { Cell::new(0) });

    extern "C" {
        fn malloc(size: usize) -> *mut c_void;
        fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
        fn free(ptr: *mut c_void);
    }

    #[no_mangle]
    unsafe extern "C" fn bmalloc(size: usize) -> *mut c_void {
        LIVE.set(LIVE.get() + 1);
        // SAFETY: plain allocation.
        unsafe { malloc(size.max(1)) }
    }

    #[no_mangle]
    unsafe extern "C" fn brealloc(ptr: *mut c_void, size: usize) -> *mut c_void {
        LIVE.set(LIVE.get() + isize::from(ptr.is_null()));
        // SAFETY: the caller passes null or a pointer from this allocator.
        unsafe { realloc(ptr, size.max(1)) }
    }

    #[no_mangle]
    pub unsafe extern "C" fn bfree(ptr: *mut c_void) {
        LIVE.set(LIVE.get() - isize::from(!ptr.is_null()));
        // SAFETY: the caller passes null or a pointer from this allocator.
        unsafe { free(ptr) }
    }

    #[no_mangle]
    unsafe extern "C" fn bmemdup(ptr: *const c_void, size: usize) -> *mut c_void {
        // SAFETY: the caller passes a buffer of that size.
        unsafe {
            let copy = bmalloc(size);
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), copy.cast(), size);
            copy
        }
    }
}

#[cfg(windows)]
type Wide = u16;
#[cfg(not(windows))]
type Wide = u32;

type Find = unsafe extern "C" fn(*const u8, *const u8) -> *const u8;
type Keyframe = unsafe extern "C" fn(*const u8, usize) -> bool;
type Parse = unsafe extern "C" fn(*mut EncoderPacket, *const EncoderPacket);
type Priority = unsafe extern "C" fn(*const EncoderPacket) -> c_int;
type Extract = unsafe extern "C" fn(
    *const u8,
    usize,
    *mut *mut u8,
    *mut usize,
    *mut *mut u8,
    *mut usize,
    *mut *mut u8,
    *mut usize,
);
type ExtractAv1 = unsafe extern "C" fn(*const u8, usize, *mut *mut u8, *mut usize, *mut *mut u8, *mut usize);
type ToWide = unsafe extern "C" fn(*const c_char, usize, *mut Wide, usize, c_int) -> usize;
type ToUtf8 = unsafe extern "C" fn(*const Wide, usize, *mut c_char, usize, c_int) -> usize;

extern "C" {
    fn c_bitstream_reader_init(r: *mut bitstream::BitstreamReader, data: *mut u8, len: usize);
    fn c_bitstream_reader_read_bits(r: *mut bitstream::BitstreamReader, bits: c_int) -> u8;
    fn c_bitstream_reader_r8(r: *mut bitstream::BitstreamReader) -> u8;
    fn c_bitstream_reader_r16(r: *mut bitstream::BitstreamReader) -> u16;
    fn c_calc_crc32(crc: u32, buf: *const c_void, size: usize) -> u32;
    fn c_metadata_obu(source: *const u8, size: usize, out: *mut *mut u8, out_size: *mut usize, kind: u8);
    fn c_metadata_obu_itu_t35(source: *const u8, size: usize, out: *mut *mut u8, out_size: *mut usize);
    fn c_obs_av1_keyframe(data: *const u8, size: usize) -> bool;
    fn c_obs_avc_find_startcode(p: *const u8, end: *const u8) -> *const u8;
    fn c_obs_avc_keyframe(data: *const u8, size: usize) -> bool;
    fn c_obs_hevc_keyframe(data: *const u8, size: usize) -> bool;
    fn c_obs_nal_find_startcode(p: *const u8, end: *const u8) -> *const u8;
    fn c_obs_parse_avc_header(header: *mut *mut u8, data: *const u8, size: usize) -> usize;
    fn c_obs_parse_avc_packet(dst: *mut EncoderPacket, src: *const EncoderPacket);
    fn c_obs_parse_avc_packet_priority(packet: *const EncoderPacket) -> c_int;
    fn c_obs_parse_hevc_packet(dst: *mut EncoderPacket, src: *const EncoderPacket);
    fn c_obs_parse_hevc_packet_priority(packet: *const EncoderPacket) -> c_int;
    fn c_utf8_to_wchar(input: *const c_char, insize: usize, out: *mut Wide, outsize: usize, flags: c_int) -> usize;
    fn c_wchar_to_utf8(input: *const Wide, insize: usize, out: *mut c_char, outsize: usize, flags: c_int) -> usize;
    fn c_obs_extract_avc_headers(
        packet: *const u8,
        size: usize,
        new_packet_data: *mut *mut u8,
        new_packet_size: *mut usize,
        header_data: *mut *mut u8,
        header_size: *mut usize,
        sei_data: *mut *mut u8,
        sei_size: *mut usize,
    );
    fn c_obs_extract_hevc_headers(
        packet: *const u8,
        size: usize,
        new_packet_data: *mut *mut u8,
        new_packet_size: *mut usize,
        header_data: *mut *mut u8,
        header_size: *mut usize,
        sei_data: *mut *mut u8,
        sei_size: *mut usize,
    );
    fn c_obs_extract_av1_headers(
        packet: *const u8,
        size: usize,
        new_packet_data: *mut *mut u8,
        new_packet_size: *mut usize,
        header_data: *mut *mut u8,
        header_size: *mut usize,
    );
}

/// Repeatable random numbers (xorshift64*).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() >> 33) as usize % limit
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }

    /// Bytes with many start codes, near misses and emulation prevention bytes.
    fn annex_b(&mut self) -> Vec<u8> {
        // Never a dangling pointer, which the C version subtracts from.
        let mut data = Vec::with_capacity(64);
        for _ in 0..self.below(12) {
            match self.below(5) {
                0 => data.extend([0, 0, 1]),
                1 => data.extend([0, 0, 0, 1]),
                2 => data.extend([0, 0, 3]),
                3 => {
                    let len = self.below(5);
                    data.extend((0..len).map(|_| self.pick(&[0, 0, 0, 1, 2, 3])));
                }
                _ => {
                    // A NAL header of either codec, then a payload
                    let first = self.next() as u8;
                    data.push(self.pick(&[first, 0x65, 0x41, 0x67, 0x68, 0x06, 0x26, 0x40, 0x42, 0x44, 0x4E]));
                    let len = self.below(40);
                    data.extend(self.bytes(len));
                }
            }
        }
        data
    }
}

/// Copies a buffer returned to C, and frees it.
unsafe fn take(data: *mut u8, size: usize) -> Option<Vec<u8>> {
    // SAFETY: the function under test returned this buffer.
    unsafe {
        let copy = (!data.is_null()).then(|| std::slice::from_raw_parts(data, size).to_vec());
        bmem::bfree(data.cast());
        copy
    }
}

fn same<T: PartialEq + Debug>(rust: T, c: T, input: &impl Debug) {
    assert_eq!(rust, c, "Rust (left) and C (right) differ for {input:02X?}");
}

fn no_leaks(test: impl FnOnce()) {
    let before = bmem::LIVE.get();
    test();
    assert_eq!(bmem::LIVE.get(), before, "allocations leaked");
}

fn packet(data: &mut [u8], priority: c_int, keyframe: bool) -> EncoderPacket {
    EncoderPacket {
        data: data.as_mut_ptr(),
        size: data.len(),
        pts: 11,
        dts: 12,
        timebase_num: 1,
        timebase_den: 240,
        kind: 1,
        keyframe,
        dts_usec: 13,
        sys_dts_usec: 14,
        priority,
        drop_priority: 15,
        track_idx: 16,
        encoder: null_mut(),
    }
}

fn parse(function: Parse, data: &mut [u8], priority: c_int) -> impl PartialEq + Debug {
    let source = packet(data, priority, false);
    let mut out = packet(&mut [], 0, false);
    // SAFETY: both packets are valid, and the output's data follows a reference count.
    unsafe {
        function(&mut out, &source);
        let start = out.data.sub(size_of::<c_long>());
        let whole = take(start, out.size + size_of::<c_long>());
        let times = (
            out.pts,
            out.dts,
            out.timebase_num,
            out.timebase_den,
            out.dts_usec,
            out.sys_dts_usec,
        );
        (
            whole,
            times,
            out.kind,
            out.keyframe,
            out.priority,
            out.drop_priority,
            out.track_idx,
            out.encoder,
        )
    }
}

fn extract(function: Extract, data: &[u8]) -> [Option<Vec<u8>>; 3] {
    let mut out = [(null_mut(), 0usize); 3];
    let [a, b, c] = &mut out;
    // SAFETY: valid input and output pointers.
    unsafe {
        function(
            data.as_ptr(),
            data.len(),
            &mut a.0,
            &mut a.1,
            &mut b.0,
            &mut b.1,
            &mut c.0,
            &mut c.1,
        );
        out.map(|(data, size)| take(data, size))
    }
}

fn extract_av1(function: ExtractAv1, data: &[u8]) -> [Option<Vec<u8>>; 2] {
    let mut out = [(null_mut(), 0usize); 2];
    let [a, b] = &mut out;
    // SAFETY: valid input and output pointers.
    unsafe {
        function(data.as_ptr(), data.len(), &mut a.0, &mut a.1, &mut b.0, &mut b.1);
        out.map(|(data, size)| take(data, size))
    }
}

fn avc_header(function: unsafe extern "C" fn(*mut *mut u8, *const u8, usize) -> usize, data: &[u8]) -> Option<Vec<u8>> {
    let mut header = null_mut();
    // SAFETY: valid input and output pointers.
    unsafe {
        let size = function(&mut header, data.as_ptr(), data.len());
        take(header, size)
    }
}

#[test]
fn start_codes() {
    let mut random = Random(1);
    let functions: [(Find, Find); 2] = [
        (nal::obs_nal_find_startcode, c_obs_nal_find_startcode),
        (avc::obs_avc_find_startcode, c_obs_avc_find_startcode),
    ];
    for _ in 0..200_000 {
        let data = random.annex_b();
        let range = data.as_ptr_range();
        // Every alignment matters to the C version.
        let start = random.below(data.len().min(8) + 1);
        for (rust, c) in functions {
            // SAFETY: both pointers belong to `data`.
            unsafe {
                let from = range.start.add(start);
                same(rust(from, range.end), c(from, range.end), &(start, &data));
            }
        }
    }
}

#[test]
fn avc_and_hevc_streams() {
    let mut random = Random(2);
    let keyframe: [(Keyframe, Keyframe); 2] = [
        (avc::obs_avc_keyframe, c_obs_avc_keyframe),
        (hevc::obs_hevc_keyframe, c_obs_hevc_keyframe),
    ];
    let priority: [(Priority, Priority); 2] = [
        (avc::obs_parse_avc_packet_priority, c_obs_parse_avc_packet_priority),
        (hevc::obs_parse_hevc_packet_priority, c_obs_parse_hevc_packet_priority),
    ];
    let mut keyframes = 0;
    no_leaks(|| {
        for _ in 0..200_000 {
            let mut data = random.annex_b();
            let start = random.below(4) as c_int - 1;
            // SAFETY: valid packets and buffers.
            unsafe {
                for (rust, c) in keyframe {
                    let found = rust(data.as_ptr(), data.len());
                    keyframes += usize::from(found);
                    same(found, c(data.as_ptr(), data.len()), &data);
                }
                for (rust, c) in priority {
                    let packet = packet(&mut data, start, false);
                    same(rust(&packet), c(&packet), &data);
                }
            }
            same(
                parse(avc::obs_parse_avc_packet, &mut data, start),
                parse(c_obs_parse_avc_packet, &mut data, start),
                &data,
            );
            same(
                parse(hevc::obs_parse_hevc_packet, &mut data, start),
                parse(c_obs_parse_hevc_packet, &mut data, start),
                &data,
            );
            same(
                extract(avc::obs_extract_avc_headers, &data),
                extract(c_obs_extract_avc_headers, &data),
                &data,
            );
            same(
                extract(hevc::obs_extract_hevc_headers, &data),
                extract(c_obs_extract_hevc_headers, &data),
                &data,
            );
        }
    });
    assert!(
        keyframes > 5_000,
        "the generated streams are too weak: {keyframes} keyframes"
    );
}

#[test]
fn avc_decoder_configuration() {
    let mut random = Random(3);
    let mut complete = 0;
    no_leaks(|| {
        for round in 0..200_000 {
            let data = if round % 4 == 0 {
                random.annex_b()
            } else {
                let profile = random.pick(&[66, 77, 100, 110, 122, 244]);
                let mut data = vec![0, 0, 0, 1, 0x67, profile, 0, 40];
                // Fewer than 32 zero bits in a row: with more, C shifts an int by 32.
                let len = random.below(24);
                data.extend((0..len).map(|index| {
                    let byte = random.next() as u8 | 0x02; // no accidental start codes
                    if index % 4 == 3 {
                        byte | 0x80
                    } else {
                        random.pick(&[byte, byte, 0, 0, 3])
                    }
                }));
                data.extend([0xFF; 8]);
                data.extend([0, 0, 0, 1, 0x68]);
                let len = random.below(8);
                data.extend(random.bytes(len));
                data
            };
            let mut rust = avc_header(avc::obs_parse_avc_header, &data);
            let mut c = avc_header(c_obs_parse_avc_header, &data);
            complete += usize::from(rust.as_ref().is_some_and(|header| header.first() == Some(&1)));
            if round % 4 == 0 {
                // An SPS may end early here. C then shifts an int by 32 while reading the
                // fields at the end of the High profiles' record.
                for header in [&mut rust, &mut c].into_iter().flatten() {
                    if matches!(header[..], [1, 100 | 110 | 122 | 244, .., 0]) {
                        header.truncate(header.len() - 4);
                    }
                }
            }
            same(rust, c, &data);
        }
    });
    assert!(
        complete > 100_000,
        "the generated headers are too weak: {complete} complete"
    );
}

#[test]
fn av1_streams() {
    let mut random = Random(4);
    no_leaks(|| {
        for _ in 0..200_000 {
            // Well-formed only: the C version reads past the end of anything else.
            let mut data = Vec::new();
            let count = random.below(6);
            for index in 0..count {
                let payload = random.below(300) + usize::from(index + 1 == count);
                let kind = random.pick(&[1, 2, 3, 4, 5, 6, 15]);
                let extension = random.below(4) == 0;
                let sized = index + 1 < count || extension || random.below(2) == 0;
                data.push(kind << 3 | u8::from(extension) << 2 | u8::from(sized) << 1);
                if extension {
                    data.push(random.next() as u8);
                }
                if sized {
                    if payload > 0x7F {
                        data.push(payload as u8 | 0x80);
                    }
                    data.push(if payload > 0x7F {
                        (payload >> 7) as u8
                    } else {
                        payload as u8
                    });
                }
                data.extend(random.bytes(payload));
            }
            // SAFETY: valid buffers.
            unsafe {
                let (start, size) = (data.as_ptr(), data.len());
                same(
                    av1::obs_av1_keyframe(start, size),
                    c_obs_av1_keyframe(start, size),
                    &data,
                );
            }
            same(
                extract_av1(av1::obs_extract_av1_headers, &data),
                extract_av1(c_obs_extract_av1_headers, &data),
                &data,
            );
        }
    });
}

#[test]
fn truncated_av1_stays_inside_the_packet() {
    let mut random = Random(5);
    no_leaks(|| {
        for _ in 0..200_000 {
            let len = random.below(24);
            let data = random.bytes(len);
            // SAFETY: a valid buffer.
            unsafe { av1::obs_av1_keyframe(data.as_ptr(), data.len()) };
            let [packet, _] = extract_av1(av1::obs_extract_av1_headers, &data);
            assert_eq!(
                packet.unwrap_or_default(),
                data,
                "extraction keeps every byte exactly once"
            );
        }
    });
    // A frame that claims 2^56 - 1 bytes
    let data = [0x32, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0x10];
    // SAFETY: a valid buffer.
    assert!(unsafe { av1::obs_av1_keyframe(data.as_ptr(), data.len()) });
}

#[test]
fn av1_metadata() {
    let mut random = Random(6);
    no_leaks(|| {
        for size in (0..600).chain([16_381, 16_382, 16_383, 70_000]) {
            let data = random.bytes(size);
            let kind = random.next() as u8;
            let run = |function: &dyn Fn(*mut *mut u8, *mut usize)| {
                let (mut out, mut out_size) = (null_mut(), 0);
                function(&mut out, &mut out_size);
                // SAFETY: the function returned this buffer.
                unsafe { take(out, out_size) }
            };
            let start = data.as_ptr();
            // SAFETY: valid buffers.
            unsafe {
                same(
                    run(&|out, len| av1::metadata_obu(start, size, out, len, kind)),
                    run(&|out, len| c_metadata_obu(start, size, out, len, kind)),
                    &size,
                );
                same(
                    run(&|out, len| av1::metadata_obu_itu_t35(start, size, out, len)),
                    run(&|out, len| c_metadata_obu_itu_t35(start, size, out, len)),
                    &size,
                );
            }
        }
    });
}

#[test]
fn bitstreams() {
    let mut random = Random(7);
    for _ in 0..20_000 {
        let len = random.below(400);
        let mut data = random.bytes(len);
        let [mut rust, mut c] = [(); 2].map(|()| bitstream::BitstreamReader::new(&mut []));
        // SAFETY: both readers point at `data`.
        unsafe {
            bitstream::bitstream_reader_init(&mut rust, data.as_mut_ptr(), len);
            c_bitstream_reader_init(&mut c, data.as_mut_ptr(), len);
            for _ in 0..random.below(200) {
                let bits = random.below(34) as c_int;
                let values = match random.below(3) {
                    0 => (
                        bitstream::bitstream_reader_r8(&mut rust).into(),
                        c_bitstream_reader_r8(&mut c).into(),
                    ),
                    1 => (
                        bitstream::bitstream_reader_r16(&mut rust),
                        c_bitstream_reader_r16(&mut c),
                    ),
                    _ => (
                        bitstream::bitstream_reader_read_bits(&mut rust, bits).into(),
                        c_bitstream_reader_read_bits(&mut c, bits).into(),
                    ),
                };
                same(values.0, values.1, &bits);
            }
        }
    }
}

#[test]
fn checksums() {
    let mut random = Random(8);
    for size in 0..2_000 {
        let data = random.bytes(size);
        let seed = random.next() as u32;
        // SAFETY: valid buffers.
        unsafe {
            same(
                crc32::calc_crc32(seed, data.as_ptr().cast(), size),
                c_calc_crc32(seed, data.as_ptr().cast(), size),
                &size,
            );
        }
    }
    // SAFETY: a valid buffer.
    let checksum = unsafe { crc32::calc_crc32(0, b"123456789".as_ptr().cast(), 9) };
    assert_eq!(checksum, 0xCBF4_3926);
}

fn to_wide(function: ToWide, text: &[u8], insize: usize, room: Option<usize>, flags: c_int) -> (usize, Vec<Wide>) {
    let mut out = vec![0x5A5A; room.unwrap_or(0) + 1];
    let target = if room.is_some() { out.as_mut_ptr() } else { null_mut() };
    // SAFETY: `text` is terminated, and `out` has more room than stated.
    let size = unsafe { function(text.as_ptr().cast(), insize, target, room.unwrap_or(0), flags) };
    (size, out)
}

fn to_utf8(function: ToUtf8, text: &[Wide], insize: usize, room: Option<usize>, flags: c_int) -> (usize, Vec<u8>) {
    let mut out = vec![0x5A; room.unwrap_or(0) + 1];
    let target = if room.is_some() {
        out.as_mut_ptr().cast()
    } else {
        null_mut()
    };
    // SAFETY: `text` is terminated, and `out` has more room than stated.
    let size = unsafe { function(text.as_ptr(), insize, target, room.unwrap_or(0), flags) };
    (size, out)
}

#[test]
fn text() {
    let mut random = Random(9);
    let mut valid = 0;
    for _ in 0..300_000 {
        let mut text = Vec::new();
        let mut wide: Vec<Wide> = Vec::new();
        for _ in 0..random.below(8) {
            let any = random.next() as u32;
            let character = random.pick(&[
                0x41,
                0x7F,
                0x80,
                0x7FF,
                0x800,
                0xFEFF,
                0xD800,
                0xFFFF,
                0x10000,
                any >> 11,
                any,
            ]);
            wide.push(character as Wide);
            match random.below(12) {
                0 => text.push(any as u8),
                1 => text.extend([0xFC | (any as u8 & 1), 0x84, 0x80, 0x80, 0x80, 0x80]),
                2 => text.extend([0xED, 0xA0, 0x80]), // a surrogate
                3 => text.extend([0xEF, 0xBB, 0xBF]), // a byte order mark
                _ => text.extend(char::from_u32(character).unwrap_or('ж').to_string().bytes()),
            }
        }
        // Without a size, the string must end at a terminator.
        let len = text.len();
        text.push(0);
        let wide_len = wide.len();
        wide.push(0);

        let flags = random.below(4) as c_int;
        let room = random.pick(&[None, Some(0), Some(1), Some(random.0 as usize % 12), Some(64)]);
        let insize = random.pick(&[0, len]);
        let rust = to_wide(utf8::utf8_to_wchar, &text, insize, room, flags);
        valid += usize::from(rust.0 > 0);
        same(
            rust,
            to_wide(c_utf8_to_wchar, &text, insize, room, flags),
            &(&text, insize, room, flags),
        );
        let insize = random.pick(&[0, wide_len]);
        same(
            to_utf8(utf8::wchar_to_utf8, &wide, insize, room, flags),
            to_utf8(c_wchar_to_utf8, &wide, insize, room, flags),
            &(&wide, insize, room, flags),
        );
    }
    assert!(valid > 50_000, "the generated text is too weak: {valid} valid");
    // SAFETY: null is allowed when there is no size.
    #[cfg(not(windows))]
    assert_eq!(unsafe { utf8::utf8_to_wchar(null(), 0, null_mut(), 0, 0) }, 0);
    let _ = null::<u8>();
}

/// `cargo test --release --features reference -- --ignored --nocapture speed`
#[test]
#[ignore = "a measurement"]
fn speed() {
    let mut random = Random(10);
    // One 300 KB slice, as in a 240 fps stream at 576 Mbit/s, without start codes inside.
    let mut data = vec![0, 0, 0, 1, 0x65];
    data.extend(random.bytes(300_000).into_iter().map(|byte| byte.max(1)));

    let time = |mut run: Box<dyn FnMut() + '_>| {
        let mut best = f64::MAX;
        for _ in 0..300 {
            let start = Instant::now();
            run();
            best = best.min(start.elapsed().as_secs_f64() * 1e6);
        }
        best
    };
    let pairs: [(&str, Parse, Parse); 2] = [
        (
            "obs_parse_avc_packet",
            avc::obs_parse_avc_packet,
            c_obs_parse_avc_packet,
        ),
        (
            "obs_parse_hevc_packet",
            hevc::obs_parse_hevc_packet,
            c_obs_parse_hevc_packet,
        ),
    ];
    let source = packet(&mut data, 0, false);
    for (name, rust, c) in pairs {
        let run = |function: Parse| {
            let mut out = source;
            // SAFETY: valid packets; the buffer starts one reference count earlier.
            unsafe {
                function(&mut out, &source);
                bmem::bfree(out.data.sub(size_of::<c_long>()).cast());
            }
        };
        println!(
            "{name}: Rust {:.1} us, C {:.1} us",
            time(Box::new(|| run(rust))),
            time(Box::new(|| run(c)))
        );
    }
}
