use std::{
    env,
    io::{self, Read},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, ExitCode},
};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--worker")) {
        let error = Command::new("python3")
            .args(["-I", "-c", include_str!("gateway.py")])
            .arg(env::current_exe().unwrap())
            .args(env::args_os().skip(1))
            .exec();
        eprintln!("Cannot start HTTPS gateway: {error}");
        return ExitCode::FAILURE;
    }
    let Some(path) = args.next() else {
        return ExitCode::FAILURE;
    };
    match worker(Path::new(&path)) {
        Ok(rows) => {
            for row in rows {
                println!("{row}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if error.to_string().starts_with("SMTP accepted") {
                return ExitCode::from(3);
            }
            ExitCode::FAILURE
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn worker(path: &Path) -> Result<Vec<String>, mailman_server::Error> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    mailman_server::dispatch(path, &input.split('\0').collect::<Vec<_>>()).await
}
