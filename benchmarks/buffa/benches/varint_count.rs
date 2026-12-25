// Focused microbench for the terminator counting used to reserve packed
// varint view storage. Run with:
// cargo bench --manifest-path benchmarks/buffa/Cargo.toml --features varint_count --bench varint_count
//
// Not part of the saved cross-implementation benchmark suite.
use buffa::encoding::count_varints;
use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};

fn scalar_count(payload: &[u8]) -> usize {
    payload.iter().filter(|&&b| b < 0x80).count()
}

fn bench_count_varints(c: &mut Criterion) {
    let mut group = c.benchmark_group("packed_varint_count");
    for size in [32usize, 256, 4096, 65_536] {
        // One continuation byte per three bytes. Every continuation has a
        // following terminator, so the sequence is a valid packed payload.
        let mut payload: Vec<u8> = (0..size)
            .map(|i| if i % 3 == 0 { 0x80 } else { (i as u8) & 0x7f })
            .collect();
        if let Some(last) = payload.last_mut() {
            *last &= 0x7f;
        }

        group.throughput(Throughput::Bytes(size as u64));
        group.bench_with_input(BenchmarkId::new("scalar", size), &payload, |b, payload| {
            b.iter(|| black_box(scalar_count(black_box(payload))))
        });
        group.bench_with_input(
            BenchmarkId::new("wordwise", size),
            &payload,
            |b, payload| b.iter(|| black_box(count_varints(black_box(payload)))),
        );
    }
    group.finish();
}

// Include allocation and drop. Reusing a Vec across iterations would hide
// the reservation cost paid when decoding a fresh owned message.
fn bench_packed_decode(c: &mut Criterion) {
    let mut group = c.benchmark_group("packed_varint_decode");
    for (label, value, len) in [
        ("small", 42_u64, 8_usize),
        ("small", 42, 100_000),
        ("two_byte", 128, 100_000),
        ("ten_byte", u64::MAX, 100_000),
    ] {
        let mut payload = Vec::new();
        for _ in 0..len {
            buffa::encoding::encode_varint(value, &mut payload);
        }
        let decode = |bytes: &[u8]| {
            let mut out = Vec::new();
            buffa::types::extend_packed_uint64(bytes, &mut out, bytes.len()).map(|()| out)
        };
        assert_eq!(decode(&payload), Ok(vec![value; len]));
        group.bench_with_input(BenchmarkId::new(label, len), &payload, |b, bytes| {
            b.iter(|| black_box(decode(black_box(bytes))))
        });
    }
    group.finish();
}

criterion_group!(benches, bench_count_varints, bench_packed_decode);
criterion_main!(benches);
