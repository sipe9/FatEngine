//! `fe-ddc`: the shared DDC server.

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
Usage:
  fe-ddc serve --dir <DIR> [--bind <ADDR:PORT>] [--token <TOKEN>]

serve  Serve the shared DDC tier over HTTP from <DIR> (default bind 0.0.0.0:7878). Clients
       set FE_DDC_SHARED=http://<host>:<port> (and FE_DDC_SHARED_WRITE=1 to upload,
       FE_DDC_TOKEN when the server has a token). Plain HTTP: use it on a trusted network.";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("serve") {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let (mut dir, mut bind, mut token) = (None::<PathBuf>, "0.0.0.0:7878".to_owned(), None);
    while let Some(arg) = args.next() {
        let value = args.next();
        match (arg.as_str(), value) {
            ("--dir", Some(v)) => dir = Some(PathBuf::from(v)),
            ("--bind", Some(v)) => bind = v,
            ("--token", Some(v)) => token = Some(v),
            _ => {
                eprintln!("fe-ddc: bad argument '{arg}'\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(dir) = dir else {
        eprintln!("fe-ddc: --dir is required\n\n{USAGE}");
        return ExitCode::from(2);
    };
    match fe_ddc::server::serve(&dir, &bind, token) {
        Ok(server) => {
            println!(
                "fe-ddc: serving {} on http://{}",
                dir.display(),
                server.addr()
            );
            loop {
                std::thread::park();
            }
        }
        Err(e) => {
            eprintln!("fe-ddc: cannot listen on {bind}: {e}");
            ExitCode::FAILURE
        }
    }
}
