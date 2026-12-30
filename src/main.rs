mod app;
mod compression;
mod config;
mod diagnostics;
mod flat;
mod products;
#[cfg(test)]
mod protocol_tests;
mod providers;
mod reply;
mod server;
mod site;
mod upstream;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let result = match config::Config::load() {
        Ok(config) => server::run(config).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("weatherkit startup or shutdown failed: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
