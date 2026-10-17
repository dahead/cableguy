mod actions;
mod control;
mod dbus;
mod dns;
mod kernel;
mod managers;
mod model;
mod netlink;
mod nl80211;
mod output;
mod problems;
mod rtnl;
mod status;
mod sys;
mod varlink;

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use actions::Action;
use model::Adapter;
use problems::{Input, Severity};

const USAGE: &str = "\
usage: cableguy [-a] [--details] [--dns-name NAME] [COMMAND]

Shows every network adapter, its state and what is wrong with it.

commands (ADAPTER is an interface name like wlan0, or a label like WLAN):
  up ADAPTER            switch an adapter on
  down ADAPTER          switch an adapter off
  connect ADAPTER [SSID]
                        connect Wi-Fi to SSID or the best known network
  disconnect ADAPTER    disconnect Wi-Fi
  reconnect ADAPTER     down, then up
  repair ADAPTER        restart an adapter and its configuration
  prefer ADAPTER        route traffic through ADAPTER by taking the others out
  fix                   find where the connection breaks and repair it

After a command the new state is shown. Changes go through iwd and
systemd-networkd; polkit may ask for a password.

options:
  -a, --all         also list virtual interfaces (bridges, veth, tunnels, lo)
  -d, --details     full view: link, addresses, routes, managers, problems
  --dns-name NAME   name the DNS check asks each nameserver for
                    (default: example.com)
  -h, --help        show this help
  -V, --version     show the version

exit status: 0 no problems, 1 problems found, 2 cableguy or the command failed";

struct Options {
    all: bool,
    details: bool,
    dns_name: String,
    action: Option<Action>,
}

fn parse_args() -> Result<Option<Options>, String> {
    let mut opts = Options {
        all: false,
        details: false,
        dns_name: dns::DEFAULT_NAME.to_owned(),
        action: None,
    };
    let mut words = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-a" | "--all" => opts.all = true,
            "-d" | "--details" => opts.details = true,
            "--dns-name" => opts.dns_name = args.next().ok_or("--dns-name needs a value")?,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("cableguy {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(format!("unknown option {other:?}"));
            }
            _ => words.push(arg),
        }
    }
    if let Some((verb, rest)) = words.split_first() {
        let action = Action::parse(verb, rest).ok_or(format!("unknown command {verb:?}"))?;
        opts.action = Some(action?);
    }
    Ok(Some(opts))
}

fn main() -> ExitCode {
    let opts = match parse_args() {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cableguy: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    let Some(action) = &opts.action else {
        return overview(&opts);
    };
    let mut ctl = control::Control::default();
    let result = actions::run(&mut ctl, action, &opts.dns_name);
    drop(ctl);
    if let Err(e) = &result {
        eprintln!("cableguy: {e}");
    }
    let code = overview(&opts);
    if result.is_err() {
        ExitCode::from(2)
    } else {
        code
    }
}

fn overview(opts: &Options) -> ExitCode {
    let net = match kernel::read() {
        Ok(net) => net,
        Err(e) => {
            eprintln!("cableguy: reading network state: {e}");
            return ExitCode::from(2);
        }
    };
    let dns = dns::check(&opts.dns_name, &net.nameservers);
    let problems = problems::detect(
        &problems::all_checks(),
        &Input {
            net: &net,
            dns: Some(&dns),
        },
    );

    let mut adapters: Vec<&Adapter> = net
        .adapters
        .iter()
        .filter(|a| opts.all || a.is_physical())
        .collect();
    adapters.sort_by_key(|a| (!a.is_physical(), a.index));

    let style = output::Style {
        color: std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
    };
    let text = if opts.details {
        output::details(&net, &adapters, &dns, &problems, style)
    } else {
        output::compact(&net, &adapters, &dns, style)
    };
    // A closed pipe (`cableguy | head -1`) is not a failure worth reporting.
    let _ = std::io::stdout().write_all(text.as_bytes());

    if problems.iter().any(|p| p.severity >= Severity::Warning) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
