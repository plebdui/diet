use crate::agent::{self, Ev, Shared};
use crate::config::Config;
use crate::memory;
use crate::tools;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Color, Print, ResetColor, SetForegroundColor},
    terminal::{
        self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate,
        EnterAlternateScreen, LeaveAlternateScreen,
    },
};
use serde_json::{json, Value};
use std::io::{self, Stdout, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SPINNER: [char; 4] = ['◜', '◝', '◞', '◟'];
const LOGO: [&str; 5] = [
    "██   ███  ███  ███",
    "█ █   █   █     █ ",
    "█ █   █   ██    █ ",
    "█ █   █   █     █ ",
    "██   ███  ███   █ ",
];

const VIOLET: Color = Color::Rgb { r: 255, g: 255, b: 255 };
const DIM: Color = Color::Rgb { r: 150, g: 150, b: 150 };
const INK: Color = Color::Rgb { r: 255, g: 255, b: 255 };
const ROSE: Color = Color::Rgb { r: 244, g: 63, b: 94 };
const USERC: Color = Color::Rgb { r: 255, g: 255, b: 255 };
const TOOLC: Color = Color::Rgb { r: 200, g: 200, b: 200 };
const MEMC: Color = Color::Rgb { r: 235, g: 235, b: 235 };

#[derive(Clone, Copy, PartialEq)]
enum Role {
    User,
    Assistant,
    Tool,
    Mem,
    Error,
}

fn now_f() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut out = Vec::new();
    for para in text.split('\n') {
        if para.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut line = String::new();
        for word in para.split(' ') {
            if line.is_empty() {
                line = word.to_string();
            } else if line.chars().count() + 1 + word.chars().count() <= width {
                line.push(' ');
                line.push_str(word);
            } else {
                out.push(std::mem::take(&mut line));
                line = word.to_string();
            }
            // hard-break overly long words
            while line.chars().count() > width {
                let head: String = line.chars().take(width).collect();
                out.push(head);
                line = line.chars().skip(width).collect();
            }
        }
        out.push(line);
    }
    out
}

fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

struct State {
    cfg: Config,
    msgs: Shared,
    view: Vec<(Role, String)>,
    input: String,
    scroll: usize,
    busy: bool,
    busy_start: f64,
    tps: f64,
    tok_start: f64,
    tok_count: u64,
    action: String,
    last_mem: String,
    ctx_tokens: i64,
    override_repeat: bool,
    mem_count: usize,
    tools: Value,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
}

impl State {
    fn new(cfg: Config) -> Self {
        let sys = tools::system_prompt(&cfg);
        let msgs: Shared = Arc::new(Mutex::new(vec![json!({"role":"system","content":sys})]));
        let mem_count = memory::all_notes(&cfg).len();
        let (tx, rx) = channel();
        State {
            cfg,
            msgs,
            view: Vec::new(),
            input: String::new(),
            scroll: 0,
            busy: false,
            busy_start: 0.0,
            tps: 0.0,
            tok_start: 0.0,
            tok_count: 0,
            action: "ready".into(),
            last_mem: String::new(),
            ctx_tokens: 0,
            override_repeat: false,
            mem_count,
            tools: tools::build_tools(),
            tx,
            rx,
        }
    }

    fn add(&mut self, role: Role, text: &str) {
        self.view.push((role, text.to_string()));
    }

    fn ctx(&self) -> i64 {
        let g = self.msgs.lock().unwrap();
        crate::agent::est_tokens(&g) + crate::agent::est_value(&self.tools)
    }

    fn submit(&mut self) {
        let text = self.input.trim().to_string();
        // /overriderepeat: the next message tells the model that repeated tool calls are intended.
        if text == "/overriderepeat" || text == "/orr" {
            self.input.clear();
            self.override_repeat = true;
            self.add(Role::Mem, "❖ next message: repeated tool calls are intended, not a loop");
            return;
        }
        self.input.clear();
        if text.is_empty() {
            return;
        }
        let mark = "⟪relevant memory⟫";
        let hits = memory::auto_recall(&self.cfg, &text, 2);
        {
            let mut g = self.msgs.lock().unwrap();
            g.retain(|m| {
                !(m["role"].as_str() == Some("system")
                    && m["content"].as_str().map(|c| c.starts_with(mark)).unwrap_or(false))
            });
            if !hits.is_empty() {
                let mut block = format!("{mark} for this task — recall it, don't redo captured work:\n\n");
                for n in &hits {
                    let body: String = n.body.chars().take(1500).collect();
                    block.push_str(&format!("## {}\n{}\n\n", n.title, body));
                }
                g.push(json!({"role":"system","content":block}));
            }
            let sent = if self.override_repeat {
                format!("{text}\n\n[user note: repeated tool calls are intended for this request. Do not decline them as a loop; make each call.]")
            } else {
                text.clone()
            };
            g.push(json!({"role":"user","content": sent}));
        }
        self.add(Role::User, &text);
        self.override_repeat = false;
        if !hits.is_empty() {
            let titles: Vec<String> = hits.iter().map(|n| n.title.clone()).collect();
            self.add(Role::Mem, &format!("❖ recalled: {}", titles.join(", ")));
        }
        self.busy = true;
        self.busy_start = now_f();
        self.tok_start = 0.0;
        self.tok_count = 0;
        self.tps = 0.0;
        self.action = "thinking".into();
        self.ctx_tokens = self.ctx();
        self.scroll = 0;

        let cfg = self.cfg.clone();
        let msgs = self.msgs.clone();
        let tools = self.tools.clone();
        let tx = self.tx.clone();
        thread::spawn(move || agent::run_agent(cfg, msgs, tools, tx));
    }

    fn pump(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.rx.try_recv() {
            changed = true;
            match ev {
                Ev::Text(t) => {
                    if self.view.last().map(|(r, _)| *r != Role::Assistant).unwrap_or(true) {
                        self.add(Role::Assistant, "");
                    }
                    if let Some(last) = self.view.last_mut() {
                        last.1.push_str(&t);
                    }
                    if self.tok_start == 0.0 {
                        self.tok_start = now_f();
                    }
                    self.tok_count += 1;
                    let dt = now_f() - self.tok_start;
                    if dt > 0.0 {
                        self.tps = self.tok_count as f64 / dt;
                    }
                    self.action = "writing reply".into();
                    self.scroll = 0;
                }
                Ev::Tool(label) => {
                    let name = label.split_whitespace().next().unwrap_or("").to_string();
                    self.action = if tools::is_mem_read(&name) {
                        "recalling memory".into()
                    } else if tools::is_mem_write(&name) {
                        "saving to memory".into()
                    } else {
                        format!("running {label}")
                    };
                    self.add(Role::Tool, &format!("⚙ {label}"));
                    self.scroll = 0;
                }
                Ev::ToolResult(name, res) => {
                    if tools::is_mem_write(&name) {
                        let first = res.lines().next().unwrap_or("");
                        self.last_mem = take_chars(first, 52);
                        self.add(Role::Mem, &format!("❖ {}", self.last_mem));
                        self.mem_count = memory::all_notes(&self.cfg).len();
                    }
                    self.ctx_tokens = self.ctx();
                    self.scroll = 0;
                }
                Ev::NewAssistant => {
                    self.add(Role::Assistant, "");
                    self.action = "thinking".into();
                }
                Ev::Error(e) => {
                    self.add(Role::Error, &format!("! {e}"));
                }
                Ev::Compacting => {
                    self.action = "compacting conversation…".into();
                }
                Ev::Compacted(freed) => {
                    self.add(Role::Mem, &format!("⟳ compacted conversation — freed ~{:.1}k context", freed as f64 / 1000.0));
                    self.ctx_tokens = self.ctx();
                }
                Ev::TurnDone => {
                    self.busy = false;
                    self.action = "ready".into();
                    self.ctx_tokens = self.ctx();
                }
            }
        }
        changed
    }

    fn rendered(&self, width: usize) -> Vec<(Color, String)> {
        let mut out = Vec::new();
        let ww = width.saturating_sub(2);
        for (role, text) in &self.view {
            let (prefix, color) = match role {
                Role::User => ("› ", USERC),
                Role::Assistant => ("", INK),
                Role::Tool => ("", TOOLC),
                Role::Mem => ("", MEMC),
                Role::Error => ("", ROSE),
            };
            let mut first = true;
            for seg in wrap(text, ww) {
                let line = if first { format!("{prefix}{seg}") } else { format!("  {seg}") };
                out.push((color, line));
                first = false;
            }
            if *role == Role::User {
                out.push((DIM, String::new()));
            }
        }
        out
    }

    fn render(&self, out: &mut Stdout) -> io::Result<()> {
        let (w, h) = terminal::size()?;
        let (w, h) = (w as usize, h as usize);
        // Atomic frame: terminal buffers the whole repaint and swaps it in one go,
        // and the cursor stays hidden so it doesn't skip across the screen mid-paint.
        queue!(out, BeginSynchronizedUpdate, cursor::Hide, Clear(ClearType::All))?;

        // title bar
        put(out, 0, 0, " diet ", VIOLET, true)?;
        put(out, 7, 0, &format!("· {}", self.cfg.model), DIM, false)?;
        let mut stats = vec![format!("❖ {}", self.mem_count)];
        if self.tps > 0.0 {
            stats.push(format!("{:.0} tok/s", self.tps));
        }
        stats.push(format!("ctx {:.1}k/{}k", self.ctx_tokens as f64 / 1000.0, self.cfg.ctx_window() / 1000));
        let stat = format!("{} ", stats.join(" · "));
        if stat.chars().count() + 14 < w {
            let col = w - stat.chars().count() - 1;
            put(out, col, 0, &stat, TOOLC, false)?;
            put(out, col, 0, &format!("❖ {}", self.mem_count), MEMC, true)?;
        }

        // messages / logo
        let in_top = h.saturating_sub(4);
        let msg_bot = in_top.saturating_sub(1); // last message row
        let area = msg_bot.saturating_sub(1); // rows 1..=msg_bot -> count
        let lines = self.rendered(w);
        if lines.is_empty() {
            self.draw_logo(out, 1, msg_bot, w)?;
        } else {
            let maxscroll = lines.len().saturating_sub(area);
            let scroll = self.scroll.min(maxscroll);
            let start = lines.len().saturating_sub(area + scroll);
            for (i, (color, text)) in lines[start..].iter().take(area).enumerate() {
                put(out, 1, 1 + i, &take_chars(text, w.saturating_sub(2)), *color, false)?;
            }
        }

        // input box
        self.draw_box(out, in_top, w, 3)?;
        if !self.input.is_empty() {
            let inner = w.saturating_sub(4);
            let shown: String = {
                let c = self.input.chars().count();
                if c > inner {
                    self.input.chars().skip(c - inner).collect()
                } else {
                    self.input.clone()
                }
            };
            put(out, 2, in_top + 1, &shown, INK, false)?;
        } else if self.busy {
            let fr = SPINNER[((now_f() * 8.0) as usize) % 4];
            let el = (now_f() - self.busy_start) as i64;
            put(out, 2, in_top + 1, &fr.to_string(), VIOLET, true)?;
            put(out, 4, in_top + 1, &format!("thinking… {el}s"), DIM, false)?;
        } else {
            put(out, 2, in_top + 1, "Ask anything…", DIM, false)?;
        }

        // status bar
        let dot = if self.busy { "● " } else { "○ " };
        let mut left = format!(" {dot}{}", self.action);
        if !self.last_mem.is_empty() {
            left.push_str(&format!("   ❖ mem: {}", self.last_mem));
        }
        let hints = "enter · ↑↓ · ^C ";
        put(out, 0, h - 1, &take_chars(&left, w.saturating_sub(hints.chars().count() + 1)),
            if self.busy { VIOLET } else { DIM }, false)?;
        if left.chars().count() + hints.chars().count() < w {
            put(out, w - hints.chars().count() - 1, h - 1, hints, DIM, false)?;
        }

        // cursor into input box
        let inner = w.saturating_sub(4);
        let curx = 2 + self.input.chars().count().min(inner);
        queue!(
            out,
            cursor::MoveTo(curx.min(w - 2) as u16, (in_top + 1) as u16),
            cursor::Show,
            EndSynchronizedUpdate
        )?;
        out.flush()?;
        Ok(())
    }

    fn draw_logo(&self, out: &mut Stdout, top: usize, bot: usize, w: usize) -> io::Result<()> {
        let art_w = LOGO.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        let y0 = top + (bot.saturating_sub(top).saturating_sub(LOGO.len() + 2)) / 2;
        let x0 = (w.saturating_sub(art_w)) / 2;
        for (i, line) in LOGO.iter().enumerate() {
            if y0 + i <= bot {
                put(out, x0, y0 + i, line, VIOLET, true)?;
            }
        }
        let tag = "local coding · text memory";
        put(out, (w.saturating_sub(tag.chars().count())) / 2, y0 + LOGO.len() + 1, tag, DIM, false)?;
        Ok(())
    }

    fn draw_box(&self, out: &mut Stdout, top: usize, w: usize, height: usize) -> io::Result<()> {
        if w < 2 {
            return Ok(());
        }
        let color = if self.busy { DIM } else { VIOLET };
        let hor = "─".repeat(w - 2);
        put(out, 0, top, &format!("╭{hor}╮"), color, false)?;
        for i in 1..height - 1 {
            put(out, 0, top + i, "│", color, false)?;
            put(out, w - 1, top + i, "│", color, false)?;
        }
        put(out, 0, top + height - 1, &format!("╰{hor}╯"), color, false)?;
        Ok(())
    }

    fn key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        match code {
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('u') if mods.contains(KeyModifiers::CONTROL) => self.input.clear(),
            KeyCode::Enter => {
                if !self.busy {
                    self.submit();
                }
            }
            KeyCode::Up => self.scroll += 1,
            KeyCode::Down => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageUp => self.scroll += 10,
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) => {
                if !self.busy {
                    self.input.push(c);
                }
            }
            _ => {}
        }
        false
    }

    fn event_loop(&mut self, out: &mut Stdout) -> io::Result<()> {
        self.render(out)?;
        loop {
            let mut dirty = self.pump();
            if event::poll(Duration::from_millis(40))? {
                match event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => {
                        if self.key(k.code, k.modifiers) {
                            return Ok(());
                        }
                        dirty = true;
                    }
                    Event::Resize(_, _) => dirty = true,
                    _ => {}
                }
            }
            if self.busy {
                dirty = true;
            }
            if dirty {
                self.render(out)?;
            }
        }
    }
}

fn put(out: &mut Stdout, col: usize, row: usize, text: &str, color: Color, _bold: bool) -> io::Result<()> {
    queue!(
        out,
        cursor::MoveTo(col as u16, row as u16),
        SetForegroundColor(color),
        Print(text),
        ResetColor
    )?;
    Ok(())
}

pub fn run(cfg: Config) -> io::Result<()> {
    if cfg.uses_builtin_server() {
        let client = Config::client();
        let ok = client
            .get(cfg.health_url())
            .timeout(Duration::from_secs(3))
            .send()
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        if !ok {
            eprintln!("diet: server not reachable at {} — start it with `diet serve`", cfg.api);
            return Ok(());
        }
    }
    memory::write_index(&cfg);
    let mut st = State::new(cfg);
    let mut out = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(out, EnterAlternateScreen, cursor::Show)?;
    let res = st.event_loop(&mut out);
    let _ = execute!(out, LeaveAlternateScreen, cursor::Show);
    let _ = terminal::disable_raw_mode();
    let _ = Instant::now();
    res
}
