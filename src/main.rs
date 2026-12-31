mod app;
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

use rustls::crypto::aws_lc_rs::default_provider as tls_provider;
use std::{env, path::PathBuf, process::ExitCode};

const HELP: &str = "\
WeatherKit  ·  Apple 天气自托管代理

用法  weatherkit [选项]

  -c, --config <文件>    指定 JSON 配置文件
  -h, --help             显示帮助
  -V, --version          显示版本

默认读取可执行文件旁的 settings.json，文件缺失时使用内置设置。
Server 配置服务，Database 配置天气数据。两项均可省略。
默认监听 http://127.0.0.1:8787，反向代理可通过 HTTP 或 Unix socket 接入。

示例  weatherkit -c /etc/weatherkit/settings.json";

fn usage_error(message: &str) -> ExitCode {
    eprintln!("weatherkit: {message}\n运行 weatherkit --help 查看用法。");
    ExitCode::from(2)
}

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let mut path = None;
    while let Some(arg) = args.next() {
        let file = match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{HELP}");
                return ExitCode::SUCCESS;
            }
            Some("-V" | "--version") => {
                println!("weatherkit {}", env!("WEATHERKIT_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some("-c" | "--config") => {
                let Some(value) = args.next() else {
                    return usage_error("--config 需要文件路径");
                };
                if value.as_encoded_bytes().starts_with(b"-") {
                    return usage_error("--config 需要文件路径");
                }
                PathBuf::from(value)
            }
            Some(value) if value.starts_with("--config=") => {
                PathBuf::from(&value["--config=".len()..])
            }
            _ => return usage_error("无法识别的参数"),
        };
        if file.as_os_str().is_empty() || path.replace(file).is_some() {
            return usage_error("请指定一个配置文件");
        }
    }
    let result = match config::Config::load(path) {
        Ok(config) => server::run(config).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            diagnostics::fatal(&error);
            ExitCode::FAILURE
        }
    }
}
