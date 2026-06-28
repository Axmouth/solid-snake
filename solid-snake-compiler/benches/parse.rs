//! Parsing throughput benchmarks.
//!
//! Corpus: `examples/sample_input.solid` repeated 10,000x (~1.2 MB, ~80k lines of real
//! syntax — `let`, `while`, arithmetic, string concat). Reports MiB/s via Criterion
//! throughput. Stages: preprocess (indentation/offside), lex (logos), parse (tokens->AST),
//! and the full source->AST pipeline.
//!
//! Run: `cargo bench -p solid-snake-compiler --bench parse`

use criterion::{Criterion, Throughput, black_box, criterion_group, criterion_main};
use solid_snake_compiler::{
    parser::{TokenStream, lexer::lex, statement::parse_program},
    preprocessor::preprocess_indentation,
};

fn bench_parse_program(c: &mut Criterion) {
    let unit = format!("{}\n", include_str!("../examples/sample_input.solid"));
    let input = unit.repeat(10_000);
    let bytes = input.len() as u64;

    let preprocessed = preprocess_indentation(&input).unwrap();
    let tokens: Vec<_> = lex(&preprocessed.transformed)
        .into_iter()
        .map(Result::unwrap)
        .collect();

    let mut group = c.benchmark_group("parse_pipeline");
    group.throughput(Throughput::Bytes(bytes));

    group.bench_function("preprocess", |b| {
        b.iter(|| preprocess_indentation(black_box(&input)).unwrap());
    });

    group.bench_function("lex", |b| {
        b.iter(|| {
            lex(black_box(&preprocessed.transformed))
                .into_iter()
                .collect::<Vec<_>>()
        });
    });

    group.bench_function("parse_only", |b| {
        let mut stream = TokenStream::new(tokens.clone());
        b.iter(|| {
            stream.reset();
            let (_ast, _errors) = parse_program(black_box(&mut stream));
        });
    });

    group.bench_function("full_pipeline", |b| {
        b.iter(|| {
            let pre = preprocess_indentation(black_box(&input)).unwrap();
            let toks: Vec<_> = lex(&pre.transformed).into_iter().map(Result::unwrap).collect();
            let mut stream = TokenStream::new(toks);
            let (_ast, _errors) = parse_program(&mut stream);
        });
    });

    group.finish();
}

criterion_group!(benches, bench_parse_program);
criterion_main!(benches);
