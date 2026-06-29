pub mod ast;
pub mod bytecode_gen;
pub mod error_reporting;
pub mod intermediate_pass1;
pub mod parser;
pub mod preprocessor;
#[cfg(test)]
pub mod test_util;

use std::{io::Read, process::exit};

use bytecode_gen::lower_program;
use colored::Colorize;
use error_reporting::report_error;
use intermediate_pass1::analyze_ast;
use preprocessor::{PreprocessResult, preprocess_indentation};

use solid_snake_vm::{
    executor::{ext::VmExecutorExt, interpreted::implimentation::VmInterpretedExecutor},
    opcodes::{DecodedInstruction, UnprocessedInstruction},
};

use crate::parser::{lexer::{error::LexingError, token::{Spanned, Token}}, statement::parse_program, TokenStream};

// TODO unary op type checking?
fn main() {
    env_logger::init();

    let file_name = "./test_data/test.ss";
    let mut source_file = std::fs::File::open(file_name).unwrap();
    let mut source = String::new();
    source_file.read_to_string(&mut source).unwrap();

    // TODO add warnings list. Same as errors but not fatal. Maybe just add them to error list tbh
    // TODO report pest errors in same way
    match preprocess_indentation(&source) {
        Ok(preprocessed) => {
            let lexed: Vec<Result<Spanned<Token>, LexingError>> = parser::lexer::lex(&preprocessed.transformed);
            let (tokens, lex_errors): (Vec<_>, Vec<_>) = lexed.into_iter().partition(Result::is_ok);
            let lex_errors: Vec<_> = lex_errors.into_iter().filter_map(Result::err).map(|e| e.to_compile_error()).collect();
            let tokens: Vec<Spanned<Token>> = tokens.into_iter().map(Result::unwrap).collect();
            let mut stream = TokenStream::new(tokens);
            let (ast, parse_errors) = parse_program(&mut stream);
            let parse_errors: Vec<_> = parse_errors.into_iter().map(|e| e.into()).collect();
            let mut context = analyze_ast(&ast);
            context.errors_mut().extend(lex_errors);
            context.errors_mut().extend(parse_errors);
            

                    let main_func = context.main_function();
                    let functions = context.functions().to_vec();

                    for ir in &main_func.body {
                        println!("{ir}");
                    }

                    let (decoded, constants, metas) =
                        match lower_program(&main_func, &functions) {
                            Ok(v) => v,
                            Err(error) => {
                                context.errors_mut().push_error(error);
                                (Vec::new(), Vec::new(), Vec::new())
                            }
                        };
                    for bc in &decoded {
                        println!("{bc:?}");
                    }

                    for error in context.errors().err_iter() {
                        report_error(error, file_name, &preprocessed)
                    }

                    if context.errors().is_fatal() {
                        let error_line = format!(
                            "Could not continue due to the above {} errors.",
                            context.errors().error_count()
                        );
                        eprintln!("\n{}\n", error_line.red().bold());
                        exit(-1);
                    }

                    let final_bc = decoded
                        .iter()
                        .flat_map(DecodedInstruction::encode)
                        .collect::<Vec<u8>>();

                    let mut vm = VmInterpretedExecutor::new(None);
                    vm.set_constants(constants);
                    vm.set_functions(metas);

                    let processed_bytecode = vm.preprocess_bytecode(&final_bc).unwrap();
                    let decoded = processed_bytecode
                        .iter()
                        .map(|(d, _)| *d)
                        .collect::<Vec<_>>();
                    // dbg!(&decoded);

                    vm.execute_processeded_bytecode(&processed_bytecode)
                        .unwrap();
        }
        Err(errors) => {
            let preprocessed = PreprocessResult {
                original: source.clone(),
                transformed: source.clone(),
                rev_offset_map: (0..source.len()).map(Some).collect(),
            };
            for err in errors.err_iter() {
                report_error(err, file_name, &preprocessed);
            }
        }
    }
}
