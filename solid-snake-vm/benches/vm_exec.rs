//! Focused execution benchmarks for the interpreted VM.
//!
//! Compares the two dispatch strategies head-to-head on the same preprocessed
//! bytecode:
//!   - `direct_match` — the run loop's current path (`DecodedInstruction::exec`)
//!   - `boxed_dyn`    — the precomputed `Box<dyn Fn>` closures
//! plus the per-program `preprocess` cost (which builds the boxed closures).
//!
//! Run: `cargo bench -p solid-snake-vm`

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use solid_snake_vm::bytecode_parser::parse_byte_code_from_txt;
use solid_snake_vm::executor::ext::VmExecutorExt;
use solid_snake_vm::executor::interpreted::implimentation::VmInterpretedExecutor;

fn iterative_src(n: i64) -> String {
    format!(
        "
LoadImmediateI64 R10 0
LoadImmediateI64 R11 1
LoadImmediateI64 R12 0
LoadImmediateI64 R13 {n}
DecrementI64 R13 1
loop:
MoveI64 R14 R11
AddI64 R11 R10 R11
MoveI64 R10 R14
IncrementI64 R12 1
LessThanI64 R15 R12 R13
JumpIf loop R15
Halt 0
"
    )
}

fn recursive_src(n: i64) -> String {
    format!(
        "
LoadImmediateI64 R1 {n}
CallFunction fib
Halt 0

fib:
    LoadImmediateI64 R2 1
    LessThanOrEqualI64 R3 R1 R2
    JumpIf fib_base_case R3
    MoveI64 R10 R1
    LoadImmediateI64 R2 1
    SubtractI64 R1 R10 R2
    CallFunction fib
    MoveI64 R11 R0
    LoadImmediateI64 R2 2
    SubtractI64 R1 R10 R2
    CallFunction fib
    MoveI64 R12 R0
    AddI64 R0 R11 R12
    Return

fib_base_case:
    MoveI64 R0 R1
    Return
"
    )
}

fn bench_exec(c: &mut Criterion, name: &str, src: &str) {
    let (bc, _) = parse_byte_code_from_txt(src);
    let mut vm = VmInterpretedExecutor::new(None);
    vm.preprocess_bytecode(&bc).unwrap();
    let pbc = vm.build_boxed_program();

    let mut g = c.benchmark_group(name);
    g.bench_function("direct_match", |b| {
        b.iter(|| vm.execute_processeded_bytecode().unwrap())
    });
    g.bench_function("boxed_dyn", |b| {
        b.iter(|| vm.execute_processeded_bytecode_boxed(black_box(&pbc)).unwrap())
    });
    g.finish();
}

fn benches(c: &mut Criterion) {
    bench_exec(c, "iterative_fib80", &iterative_src(80));
    bench_exec(c, "recursive_fib20", &recursive_src(20));
    bench_exec(c, "recursive_fib25", &recursive_src(25));

    // Per-program preprocessing (builds the boxed closures).
    let (bc, _) = parse_byte_code_from_txt(&recursive_src(25));
    let mut vm = VmInterpretedExecutor::new(None);
    c.bench_function("preprocess_recursive", |b| {
        b.iter(|| black_box(vm.preprocess_bytecode(black_box(&bc)).unwrap()))
    });
}

criterion_group!(benches_group, benches);
criterion_main!(benches_group);
