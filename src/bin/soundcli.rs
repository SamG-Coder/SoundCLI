fn main() {
    std::process::exit(soundcli::cli::main(std::env::args().skip(1).collect()));
}
