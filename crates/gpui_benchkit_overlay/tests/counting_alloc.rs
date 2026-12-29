use gpui_benchkit_overlay::{alloc_totals, CountingAlloc};

#[global_allocator]
static A: CountingAlloc = CountingAlloc;

#[test]
fn counting_alloc_counts() {
    let before = alloc_totals();
    let mut keep = Vec::new();
    for _ in 0..10 {
        keep.push(std::hint::black_box(Vec::<u8>::with_capacity(4096)));
    }
    let after = alloc_totals();
    std::hint::black_box(&keep);
    assert!(after.count >= before.count + 10, "{before:?} -> {after:?}");
    assert!(
        after.bytes >= before.bytes + 40_960,
        "{before:?} -> {after:?}"
    );
}

#[test]
fn realloc_counts_new_size() {
    let mut v: Vec<u8> = Vec::with_capacity(16);
    let before = alloc_totals();
    v.reserve_exact(100_000);
    let after = alloc_totals();
    std::hint::black_box(&v);
    assert!(after.count > before.count);
    assert!(after.bytes >= before.bytes + 100_000);
}
