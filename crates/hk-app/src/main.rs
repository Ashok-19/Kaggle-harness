//! `hk-app`: the desktop app. `hk-app --socket <path>` points it at `hk mock-serve` for
//! development; `--bench startup|idle|scroll|tscroll|type` prints frame timings and exits.

use hk_app::app::{App, Args};
use hk_app::{backend, instance, paths};

const HELP: &str = "hk-app: the Kaggle harness desktop app

USAGE: hk-app [--instance NAME] [--socket PATH] [--instance-socket PATH] [--open ROUTE] [--bench startup|idle|scroll|tscroll|type]

  --instance NAME         run for an isolated service instance (also HK_INSTANCE=NAME): unit
                          hk-NAME.service, socket $XDG_RUNTIME_DIR/hk-NAME/ctl.sock, app files in
                          ~/.config/hk-NAME and ~/.local/state/hk-NAME
  --socket PATH           control socket (default $XDG_RUNTIME_DIR/hk/ctl.sock). Point it at
                          `hk mock-serve --fixture fixtures/titanic --socket PATH` to develop
                          against the recorded Titanic run; service control is off then.
  --instance-socket PATH  single-instance socket (default $XDG_RUNTIME_DIR/hk/app.sock)
  --open ROUTE            overview | inbox | ideas | compute | settings | setup | kickoff | comp:<slug>
  --pane PANE             open a right pane: ledger | ideas | plan | jobs | gates | compute |
                          objective | records
  --tab TAB               a tab of the ideas screen (board | directions | research | tombstones)
                          or the records pane (digest | events | facts | audits | git |
                          sources | cv), or a settings page (general | notifications | ...)
  --show WHAT             once data arrives: palette | cheatsheet | actions | slash | service |
                          comp-menu | view | find:TEXT | search:TEXT | cursor:N | exp:ID |
                          diff:ID | prompt | columns | ledger-menu:filter|more|display |
                          run:NAME (the Live tab on that run)
                          (for screenshots; no input is sent)
  --bench MODE            startup: time to the first frame; idle: frames and CPU while idle;
                          scroll: frame CPU while the ledger pane scrolls HK_BENCH_ROWS (10000) rows
                          tscroll: the same for the transcript (HK_BENCH_ITEMS synthetic items;
                          open a competition: --open comp:<slug>)
                          type: keystroke-to-frame latency, typing into the composer every 90 ms
                          (--open comp:<slug>). Nothing outside the app gets input.
  --script FILE           (builds with --features e2e only) run the steps in FILE through the
                          app's own messages, then exit 0, or 1 at the first failed wait/assert;
                          refused unless --instance is given or --socket has an `e2e` component
                          (crates/hk-app/scripts/e2e/README.md)
  --state-out FILE        (e2e) a JSON snapshot of the app after every step
";

/// Keep the app on the AMD iGPU (wgpu's default picks the RTX 3050 and wakes it), as in the
/// spike. Set before wgpu initialises; HK_ANY_GPU=1 disables the pinning.
fn pin_igpu() {
    if std::env::var_os("HK_ANY_GPU").is_some() {
        return;
    }
    let set = |k: &str, v: &str| {
        if std::env::var_os(k).is_none() {
            std::env::set_var(k, v)
        }
    };
    set("WGPU_POWER_PREF", "low");
    set("WINIT_X11_SCALE_FACTOR", "1");
    set("WGPU_BACKEND", "vulkan");
    if std::path::Path::new("/usr/share/vulkan/icd.d/radeon_icd.json").exists() {
        set("VK_DRIVER_FILES", "/usr/share/vulkan/icd.d/radeon_icd.json");
    }
    if std::path::Path::new("/usr/share/glvnd/egl_vendor.d/50_mesa.json").exists() {
        set("__EGL_VENDOR_LIBRARY_FILENAMES", "/usr/share/glvnd/egl_vendor.d/50_mesa.json");
    }
}

/// What only the command line carries (not `Args`).
#[derive(Default)]
struct Extra {
    inst_socket: Option<std::path::PathBuf>,
    instance: Option<String>,
    script: Option<std::path::PathBuf>,
    state_out: Option<std::path::PathBuf>,
}

fn parse_args() -> Result<(Args, Extra), String> {
    let mut a = Args { socket: None, bench: None, open: None, pane: None, tab: None, show: None };
    let mut ex = Extra::default();
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        let mut val = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        match x.as_str() {
            "--socket" => a.socket = Some(val("--socket")?.into()),
            "--instance-socket" => ex.inst_socket = Some(val("--instance-socket")?.into()),
            "--instance" => ex.instance = Some(val("--instance")?),
            "--script" => ex.script = Some(val("--script")?.into()),
            "--state-out" => ex.state_out = Some(val("--state-out")?.into()),
            "--open" => a.open = Some(val("--open")?),
            "--bench" => a.bench = Some(val("--bench")?),
            "--pane" => a.pane = Some(val("--pane")?),
            "--tab" => a.tab = Some(val("--tab")?),
            "--show" => a.show = Some(val("--show")?),
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            o => return Err(format!("unknown argument {o}\n\n{HELP}")),
        }
    }
    if (ex.script.is_some() || ex.state_out.is_some()) && !cfg!(feature = "e2e") {
        return Err("--script and --state-out need a build with the e2e feature (cargo build -p hk-app --features e2e); the release app has no automation hook".into());
    }
    Ok((a, ex))
}

/// `--script`: read and check the script, refuse the real service, hand the runner to the app.
#[cfg(feature = "e2e")]
fn setup_script(x: &Extra, socket: &std::path::Path, custom: bool) {
    let Some(path) = &x.script else { return };
    if let Err(e) = hk_app::e2e::guard(paths::instance(), socket, custom, &paths::default_ctl_socket()) {
        eprintln!("hk-app: {e}");
        std::process::exit(2);
    }
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("hk-app: {}: {e}", path.display());
        std::process::exit(2);
    });
    let steps = hk_app::e2e::parse_script(&text).unwrap_or_else(|e| {
        eprintln!("hk-app: {}: {e}", path.display());
        std::process::exit(2);
    });
    let out = std::env::var_os("HK_E2E_OUT").map(std::path::PathBuf::from).or_else(|| x.state_out.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()))).unwrap_or_else(std::env::temp_dir);
    let mut r = hk_app::e2e::Runner::new(steps, x.state_out.clone(), out);
    r.exit = true;
    eprintln!("hk-app: running {} ({} steps) against {}", path.display(), r.steps.len(), socket.display());
    hk_app::e2e::configure(r);
}

fn main() -> iced::Result {
    hk_app::bench::init();
    let (args, extra) = match parse_args() {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    // The instance first: every path below (socket, app files, unit) follows it.
    if let Err(e) = paths::set_instance(extra.instance.as_deref()) {
        eprintln!("hk-app: {e}");
        std::process::exit(2);
    }
    pin_igpu();
    let listener = match instance::claim(&extra.inst_socket.clone().unwrap_or_else(paths::app_socket)) {
        Ok(instance::Claim::Secondary) => {
            eprintln!("hk-app is already running: asked it to come forward");
            return Ok(());
        }
        Ok(instance::Claim::Primary(l)) => Some(l),
        Err(e) => {
            eprintln!("hk-app: single-instance socket unavailable ({e}); continuing");
            None
        }
    };
    let (settings, _, _) = hk_app::settings::Settings::load(&paths::settings_file());
    let layout = hk_app::layout::Layout::load(&paths::layout_file());
    let socket = args.socket.clone().or_else(|| (!settings.socket_path.is_empty()).then(|| settings.socket_path.clone().into())).unwrap_or_else(paths::ctl_socket);
    #[cfg(feature = "e2e")]
    setup_script(&extra, &socket, args.socket.is_some());
    let tx = hk_app::app::start_backend(backend::Config { socket, custom_socket: args.socket.is_some() }, listener);
    if let Some(b) = &args.bench {
        hk_app::bench::start(b);
    }
    let w = &layout.window;
    // The app's zoom scales the window too: open it at the saved size in screen pixels.
    let z = settings.zoom();
    let window = iced::window::Settings {
        size: iced::Size::new(w.width / z, w.height / z),
        position: match (w.x, w.y) {
            (Some(x), Some(y)) => iced::window::Position::Specific(iced::Point::new(x / z, y / z)),
            _ => iced::window::Position::Centered,
        },
        min_size: Some(iced::Size::new(960.0, 600.0)),
        decorations: false,
        exit_on_close_request: false,
        // WM_CLASS / app id = the desktop entry's basename (kaggle-harness.desktop).
        platform_specific: iced::window::settings::PlatformSpecific { application_id: "kaggle-harness".into(), ..Default::default() },
        ..Default::default()
    };
    let font = iced::Font::with_name(hk_app::theme::family(&settings.appearance.ui_font));
    let mut app = iced::application(move || App::new(&args, tx.clone()), App::update, App::view);
    for f in hk_app::theme::FONTS {
        app = app.font(f);
    }
    app.title(App::title)
        .subscription(App::subscription)
        .theme(App::theme)
        .scale_factor(App::scale_factor)
        .default_font(font)
        .window(window)
        .run()
}
