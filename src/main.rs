mod dns;
mod managers;
mod model;
mod problems;
mod source;
mod ui;
mod worker;

use eframe::egui;

const USAGE: &str = "\
usage: cableguy [--dns-name NAME]

Shows every network adapter, its state and what is wrong with it.

options:
  --dns-name NAME   name the DNS check asks each nameserver for
                    (default: example.com)
  -h, --help        show this help
  -V, --version     show the version";

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let mut dns_name = dns::DEFAULT_NAME.to_owned();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dns-name" => match args.next() {
                Some(name) => dns_name = name,
                None => anyhow::bail!("--dns-name needs a value\n\n{USAGE}"),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("cableguy {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => anyhow::bail!("unknown argument {other:?}\n\n{USAGE}"),
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("cableguy")
            .with_app_id("cableguy")
            .with_inner_size([560.0, 640.0])
            .with_min_inner_size([380.0, 300.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "cableguy",
        options,
        Box::new(move |cc| {
            let handle = worker::spawn(cc.egui_ctx.clone(), dns_name);
            Ok(Box::new(ui::App::new(handle)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
