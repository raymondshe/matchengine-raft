fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(api_tests::runner::main_with_args(&args));
}
