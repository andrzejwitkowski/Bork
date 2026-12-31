use bork::diag::Diagnostic;
use bork::{dump::dump_arenas, frontend};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;

fn usage(status: i32) -> ! {
    let msg =
        "Usage: bork [--dump-arenas] <file.bork>\n       bork build [-g] [--layout=<list>] [--layout-strict] [--layout-report <path>] [-o <path>] <file.bork>\n       bork build --emit-mir [-o <path>] <file.bork>";
    if status == 0 {
        println!("{msg}");
    } else {
        eprintln!("{msg}");
    }
    process::exit(status);
}

fn main() {
    let mut args = env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("build") {
        args.next();
        build_command(args.collect());
    }

    let mut dump = false;
    let mut file: Option<String> = None;

    for arg in args {
        match arg.as_str() {
            "--dump-arenas" => dump = true,
            "-h" | "--help" => usage(0),
            other if other.starts_with('-') => {
                eprintln!("unknown flag: {other}");
                usage(2);
            }
            other => {
                if file.is_some() {
                    eprintln!("unexpected argument: {other}");
                    usage(2);
                }
                file = Some(other.to_string());
            }
        }
    }

    let Some(path) = file else {
        usage(2);
    };

    let source = read_source(&path);
    let result = frontend::check(&source);
    print_diagnostics(&path, &source, &result.diagnostics);
    print_diagnostics(&path, &source, &result.warnings);

    if dump {
        if let Some(report) = &result.report {
            print!("{}", dump_arenas(report));
        }
    }

    if !result.is_ok() {
        process::exit(1);
    }
}

fn build_command(args: Vec<String>) -> ! {
    let mut debug = false;
    let mut emit_mir = false;
    let mut layout: Option<String> = None;
    let mut strict = false;
    let mut report: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut file: Option<String> = None;

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-g" => debug = true,
            "--emit-mir" => emit_mir = true,
            "--layout-strict" => strict = true,
            "--layout-report" => match args.next() {
                Some(path) => {
                    if report.replace(PathBuf::from(path)).is_some() {
                        eprintln!("--layout-report given twice");
                        usage(2);
                    }
                }
                None => {
                    eprintln!("--layout-report requires a path");
                    usage(2);
                }
            },
            other if other.starts_with("--layout=") => {
                if layout.replace(other["--layout=".len()..].to_string()).is_some() {
                    eprintln!("--layout given twice; name all layouts in one list");
                    usage(2);
                }
            }
            "-o" => match args.next() {
                Some(path) => output = Some(PathBuf::from(path)),
                None => {
                    eprintln!("-o requires a path");
                    usage(2);
                }
            },
            "-h" | "--help" => usage(0),
            other if other.starts_with('-') => {
                eprintln!("unknown flag: {other}");
                usage(2);
            }
            other => {
                if file.is_some() {
                    eprintln!("unexpected argument: {other}");
                    usage(2);
                }
                file = Some(other.to_string());
            }
        }
    }

    let Some(path) = file else {
        usage(2);
    };
    if emit_mir {
        if layout.is_some() || strict || report.is_some() {
            eprintln!("--layout, --layout-strict and --layout-report have no meaning with --emit-mir, which builds no program");
            usage(2);
        }
        run_emit_mir(&path, output.as_deref())
    }
    let output = output.unwrap_or_else(|| PathBuf::from(&path).with_extension(""));
    if report.as_deref().is_some_and(|report| paths_overlap(path.as_ref(), report) || paths_overlap(&output, report)) {
        eprintln!("error: the layout report would overwrite the input or the program");
        process::exit(2);
    }
    if paths_overlap(path.as_ref(), &output) {
        eprintln!("error: output path would overwrite input file");
        process::exit(2);
    }
    run_build(&path, &output, debug, layout.as_deref().unwrap_or("default"), strict, report.as_deref())
}

/// Prints the MIR of `path` to stdout, or to `output` when given. Needs no LLVM.
fn run_emit_mir(path: &str, output: Option<&std::path::Path>) -> ! {
    let source = read_source(path);
    let result = frontend::check(&source);
    print_diagnostics(path, &source, &result.warnings);
    match bork::mir::emit::emit_mir_with_source(&result, Some(&source)) {
        Ok(text) => {
            match output {
                Some(file) => {
                    if paths_overlap(path.as_ref(), file) {
                        eprintln!("error: output path would overwrite input file");
                        process::exit(2);
                    }
                    if let Err(e) = fs::write(file, text) {
                        eprintln!("error: {}: {e}", file.display());
                        process::exit(2);
                    }
                }
                None => print!("{text}"),
            }
            process::exit(0);
        }
        Err(diagnostics) => {
            print_diagnostics(path, &source, &diagnostics);
            process::exit(1);
        }
    }
}

#[cfg(feature = "codegen")]
fn run_build(path: &str, output: &std::path::Path, debug: bool, layout: &str, strict: bool, report: Option<&std::path::Path>) -> ! {
    use bork::codegen::{build_with_options, layout::Request, BuildError, BuildOptions, SourceContext};

    let layout = Request::parse(layout, strict).unwrap_or_else(|message| {
        eprintln!("error: {message}");
        process::exit(2);
    });

    let source = read_source(path);
    let result = frontend::check(&source);
    print_diagnostics(path, &source, &result.warnings);
    match build_with_options(
        &result,
        output,
        BuildOptions { debug, layout },
        Some(SourceContext {
            path: std::path::Path::new(path),
            text: &source,
        }),
    ) {
        Ok(plan) => {
            if let Some(warning) = plan.warning() {
                eprintln!("warning: {warning}");
            }
            if let Some(path) = report {
                // Checked before the build as well; now the program exists, and with it what a file system thinks of the two names.
                if paths_overlap(output, path) {
                    eprintln!("error: the layout report would overwrite the program");
                    process::exit(2);
                }
                if let Err(err) = fs::write(path, plan.report()) {
                    eprintln!("error: {}: {err}", path.display());
                    process::exit(2);
                }
            }
            process::exit(0)
        }
        Err(BuildError::Diagnostics(diagnostics)) => {
            print_diagnostics(path, &source, &diagnostics);
            process::exit(1);
        }
        Err(BuildError::Toolchain(message)) => {
            eprintln!("error: {message}");
            process::exit(2);
        }
    }
}

#[cfg(not(feature = "codegen"))]
fn run_build(_path: &str, _output: &std::path::Path, _debug: bool, _layout: &str, _strict: bool, _report: Option<&std::path::Path>) -> ! {
    eprintln!("error: `bork build` requires bork to be compiled with the `codegen` feature");
    process::exit(2);
}

/// Whether writing one path would write the other: the same path, another spelling of it, a link to it, or a hard link. Neither has to exist yet.
fn paths_overlap(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b || matches!((write_target(a), write_target(b)), (Some(a), Some(b)) if a == b) {
        return true;
    }
    // A hard link is a different path to the same file; `fs::write` would truncate the source through it.
    #[cfg(unix)]
    if let (Ok(a), Ok(b)) = (fs::metadata(a), fs::metadata(b)) {
        use std::os::unix::fs::MetadataExt;
        return a.dev() == b.dev() && a.ino() == b.ino();
    }
    false
}

/// The file that writing to `path` creates or replaces, without links and `..`. `None` if its directory does not exist.
fn write_target(path: &std::path::Path) -> Option<PathBuf> {
    let mut path = path.to_path_buf();
    // A link to a file that does not exist yet cannot be canonicalized, but a write goes through it. The limit is that of Linux.
    for _ in 0..40 {
        if let Ok(found) = fs::canonicalize(&path) {
            return Some(found);
        }
        let directory = match path.parent() {
            Some(parent) if parent != std::path::Path::new("") => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        match fs::read_link(&path) {
            Ok(target) => path = directory.join(target),
            Err(_) => return Some(fs::canonicalize(directory).ok()?.join(path.file_name()?)),
        }
    }
    None
}

fn read_source(path: &str) -> String {
    match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("failed to read {path}: {err}");
            process::exit(1);
        }
    }
}

fn print_diagnostics(path: &str, source: &str, diagnostics: &[Diagnostic]) {
    let at = |span: Option<bork::span::Span>| match span {
        Some(span) => {
            let before = &source[..span.start.min(source.len())];
            let line = before.matches('\n').count() + 1;
            let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
            format!("{path}:{line}:{col}")
        }
        None => path.to_string(),
    };
    for diag in diagnostics {
        let severity = match diag.severity {
            bork::diag::Severity::Error => "error",
            bork::diag::Severity::Warning => "warning",
        };
        eprintln!("{}: {severity}: {}: {}", at(diag.span), diag.phase, diag.message);
        for note in &diag.notes {
            eprintln!("{}: note: {}", at(note.span), note.message);
        }
    }
}
