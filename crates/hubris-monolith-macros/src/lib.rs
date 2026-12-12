use proc_macro::{Delimiter, Group, TokenStream, TokenTree};

fn compile_error(msg: &str) -> TokenStream {
    format!("compile_error!({msg:?});").parse().unwrap()
}

fn parse_string_lit(tt: &TokenTree) -> Result<String, String> {
    if let TokenTree::Literal(lit) = tt {
        let s = lit.to_string();
        if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
            return Ok(s[1..s.len() - 1].to_string());
        }
    }
    Err(format!("expected string literal, found `{tt}`"))
}

fn parse_u64_lit(tt: &TokenTree) -> Result<u64, String> {
    if let TokenTree::Literal(lit) = tt {
        let raw = lit.to_string().replace('_', "");
        if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
            return u64::from_str_radix(hex, 16)
                .map_err(|_| format!("invalid hex integer `{lit}`"));
        }
        return raw
            .parse::<u64>()
            .map_err(|_| format!("invalid integer `{lit}`"));
    }
    Err(format!("expected integer literal, found `{tt}`"))
}

fn parse_bool_lit(tt: &TokenTree) -> Result<bool, String> {
    if let TokenTree::Ident(id) = tt {
        match id.to_string().as_str() {
            "true" => return Ok(true),
            "false" => return Ok(false),
            _ => {}
        }
    }
    Err(format!("expected `true` or `false`, found `{tt}`"))
}

fn valid_ident_name(s: &str) -> bool {
    !s.is_empty()
        && !s.chars().next().unwrap().is_ascii_digit()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn asm_byte_directives(s: &str) -> String {
    let mut lines = Vec::new();
    for chunk in s.as_bytes().chunks(16) {
        let bytes: Vec<String> = chunk.iter().map(|b| format!("0x{b:02x}")).collect();
        lines.push(format!("\".byte {}\"", bytes.join(", ")));
    }
    lines.join(",\n")
}

/// Split a `TokenStream` on top-level commas.
fn split_top_level_commas(ts: TokenStream) -> Vec<Vec<TokenTree>> {
    let mut parts = Vec::new();
    let mut cur = Vec::new();
    for tt in ts {
        if matches!(&tt, TokenTree::Punct(p) if p.as_char() == ',') {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(tt);
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

enum PrioritySpec {
    Numeric(u8),
    Idle,
}

enum RamSpec {
    Stack(u64),
    TotalRam(u64),
}

struct TaskAttr {
    name: String,
    priority: PrioritySpec,
    ram: RamSpec,
    start: bool,
    uses: Vec<String>,
    interrupts: Vec<(String, String)>, // (IRQ_NAME, CONST_IDENT)
    notifications: Vec<String>,        // [CONST_IDENT, ...]
}

fn parse_task_attr(attr: TokenStream) -> Result<TaskAttr, String> {
    let mut name: Option<String> = None;
    let mut priority: Option<PrioritySpec> = None;
    let mut stack: Option<u64> = None;
    let mut ram: Option<u64> = None;
    let mut start: Option<bool> = None;
    let mut uses: Vec<String> = Vec::new();
    let mut interrupts: Vec<(String, String)> = Vec::new();
    let mut notifications: Vec<String> = Vec::new();

    for entry in split_top_level_commas(attr) {
        if entry.len() < 3 {
            return Err("expected `key = value` in #[task(...)]".into());
        }
        let key = match &entry[0] {
            TokenTree::Ident(id) => id.to_string(),
            other => return Err(format!("expected attribute key, found `{other}`")),
        };
        if !matches!(&entry[1], TokenTree::Punct(p) if p.as_char() == '=') {
            return Err(format!("expected `=` after `{key}`"));
        }
        if entry.len() != 3 {
            return Err(format!("unexpected extra tokens for `{key}`"));
        }
        let val = &entry[2];

        match key.as_str() {
            "name" => {
                let s = parse_string_lit(val)?;
                if !valid_ident_name(&s) {
                    return Err(format!(
                        "invalid task name `{s}` (must be ASCII alphanumeric/underscore, not starting with a digit)"
                    ));
                }
                name = Some(s);
            }
            "priority" => {
                if let TokenTree::Literal(lit) = val {
                    let raw = lit.to_string();
                    if raw == "\"idle\"" {
                        priority = Some(PrioritySpec::Idle);
                    } else {
                        let n = parse_u64_lit(val)?;
                        if n > 254 {
                            return Err(format!("priority must be 0..=254, got {n}"));
                        }
                        priority = Some(PrioritySpec::Numeric(n as u8));
                    }
                } else {
                    return Err("`priority` must be an integer (0..=254) or `\"idle\"`".into());
                }
            }
            "stack" => {
                stack = Some(parse_u64_lit(val)?);
            }
            "ram" => {
                ram = Some(parse_u64_lit(val)?);
            }
            "start" => {
                start = Some(parse_bool_lit(val)?);
            }
            "uses" => {
                let TokenTree::Group(g) = val else {
                    return Err("`uses` must be a bracketed list like `uses = [\"uart0\"]`".into());
                };
                if g.delimiter() != Delimiter::Bracket {
                    return Err("`uses` must use `[...]`".into());
                }
                for item in split_top_level_commas(g.stream()) {
                    if item.len() != 1 {
                        return Err("each entry in `uses` must be a single string literal".into());
                    }
                    uses.push(parse_string_lit(&item[0])?);
                }
            }
            "interrupts" => {
                let TokenTree::Group(g) = val else {
                    return Err(
                        "`interrupts` must be a map like `interrupts = { UART0_IRQ => UART_MASK }`"
                            .into(),
                    );
                };
                if g.delimiter() != Delimiter::Brace {
                    return Err("`interrupts` must use `{...}`".into());
                }
                for item in split_top_level_commas(g.stream()) {
                    // Expect: IRQ_NAME => MASK_CONST  (4 tokens: ident, '=', '>', ident)
                    if item.len() != 4 {
                        return Err(
                            "expected `IRQ_NAME => CONST_NAME` inside `interrupts = { ... }`"
                                .into(),
                        );
                    }
                    let irq_name = match &item[0] {
                        TokenTree::Ident(id) => id.to_string(),
                        TokenTree::Literal(_) => parse_string_lit(&item[0])?,
                        other => return Err(format!("invalid IRQ name `{other}`")),
                    };
                    let is_arrow = matches!(&item[1], TokenTree::Punct(p) if p.as_char() == '=')
                        && matches!(&item[2], TokenTree::Punct(p) if p.as_char() == '>');
                    if !is_arrow {
                        return Err("expected `=>` in `interrupts` entry".into());
                    }
                    let mask_ident = match &item[3] {
                        TokenTree::Ident(id) => id.to_string(),
                        other => {
                            return Err(format!(
                                "expected Rust constant identifier after `=>`, found `{other}`"
                            ));
                        }
                    };
                    interrupts.push((irq_name, mask_ident));
                }
            }
            "notifications" => {
                let TokenTree::Group(g) = val else {
                    return Err(
                        "`notifications` must be a list like `notifications = [TIMER, WAKE]`"
                            .into(),
                    );
                };
                if g.delimiter() != Delimiter::Bracket {
                    return Err("`notifications` must use `[...]`".into());
                }
                for item in split_top_level_commas(g.stream()) {
                    if item.len() != 1 {
                        return Err("each entry in `notifications` must be an identifier".into());
                    }
                    match &item[0] {
                        TokenTree::Ident(id) => notifications.push(id.to_string()),
                        other => {
                            return Err(format!(
                                "expected identifier in `notifications`, found `{other}`"
                            ));
                        }
                    }
                }
            }
            other => return Err(format!("unknown #[task] option `{other}`")),
        }
    }

    let name = name.ok_or_else(|| "#[task] requires `name = \"...\"`".to_string())?;
    let priority = priority
        .ok_or_else(|| "#[task] requires `priority = <0..=254>` or `priority = \"idle\"`".to_string())?;
    let ram = match (stack, ram) {
        (Some(s), None) => RamSpec::Stack(s),
        (None, Some(r)) => RamSpec::TotalRam(r),
        (Some(_), Some(_)) => {
            return Err("#[task] cannot specify both `stack = ...` and `ram = ...`".into());
        }
        (None, None) => {
            return Err("#[task] requires either `stack = <bytes>` or `ram = <bytes>`".into());
        }
    };
    let start = start.ok_or_else(|| "#[task] requires explicit `start = true` or `start = false`".to_string())?;

    Ok(TaskAttr {
        name,
        priority,
        ram,
        start,
        uses,
        interrupts,
        notifications,
    })
}

/// Declares a Hubris task entrypoint compiled via `megabin`.
///
/// Example:
/// ```ignore
/// #[hubris_monolith::task(
///     name = "pong",
///     priority = 1,
///     stack = 1024,
///     start = true,
///     uses = ["uart0"],
///     interrupts = { UART0_RX => UART_IRQ },
///     notifications = [TIMER],
/// )]
/// fn pong_main() -> ! { ... }
/// ```
#[proc_macro_attribute]
pub fn task(attr: TokenStream, item: TokenStream) -> TokenStream {
    let cfg = match parse_task_attr(attr) {
        Ok(c) => c,
        Err(e) => return compile_error(&e),
    };

    let tokens: Vec<TokenTree> = item.into_iter().collect();
    if tokens.is_empty() {
        return compile_error("#[task] must be applied to a function");
    }

    // Assign notification bitmasks (1 << 0, 1 << 1, ...) for interrupts + notifications.
    let mut const_defs = String::new();
    let mut irq_json_entries: Vec<String> = Vec::new();
    let mut next_bit: u32 = 0;

    for (irq_name, mask_ident) in &cfg.interrupts {
        if next_bit >= 32 {
            return compile_error("too many notification bits on task (maximum 32)");
        }
        let mask = 1u32 << next_bit;
        next_bit += 1;
        const_defs.push_str(&format!(
            "#[allow(dead_code)] const {mask_ident}: u32 = 0x{mask:08x};\n"
        ));
        irq_json_entries.push(format!(
            "{{\"irq\":{},\"mask\":{mask}}}",
            json_escape(irq_name)
        ));
    }
    for notif_ident in &cfg.notifications {
        if next_bit >= 32 {
            return compile_error("too many notification bits on task (maximum 32)");
        }
        let mask = 1u32 << next_bit;
        next_bit += 1;
        const_defs.push_str(&format!(
            "#[allow(dead_code)] const {notif_ident}: u32 = 0x{mask:08x};\n"
        ));
    }

    // Inject notification const definitions at the top of the function body `{ ... }`
    let last_idx = tokens.len() - 1;
    let mut fn_stream = TokenStream::new();
    for (i, tt) in tokens.into_iter().enumerate() {
        if i == last_idx {
            if let TokenTree::Group(g) = tt {
                if g.delimiter() == Delimiter::Brace {
                    let mut body: TokenStream = const_defs.parse().unwrap();
                    body.extend(g.stream());
                    fn_stream.extend([TokenTree::Group(Group::new(Delimiter::Brace, body))]);
                    continue;
                }
            }
            return compile_error("#[task] expected function body `{ ... }`");
        }
        fn_stream.extend([tt]);
    }

    // Build non-SHF_ALLOC `.hubris.tasks` metadata JSON line
    let prio_json = match cfg.priority {
        PrioritySpec::Numeric(p) => format!("{p}"),
        PrioritySpec::Idle => "\"idle\"".to_string(),
    };
    let (ram_mode, ram_bytes) = match cfg.ram {
        RamSpec::Stack(s) => ("stack", s),
        RamSpec::TotalRam(r) => ("ram", r),
    };
    let uses_json: Vec<String> = cfg.uses.iter().map(|u| json_escape(u)).collect();
    let entry_symbol = format!("__hubris_task_{}", cfg.name);

    let meta_json = format!(
        "{{\"kind\":\"task\",\"name\":{},\"symbol\":{},\"priority\":{},\"ram_mode\":{},\"ram_bytes\":{},\"start\":{},\"uses\":[{}],\"interrupts\":[{}]}}\n",
        json_escape(&cfg.name),
        json_escape(&entry_symbol),
        prio_json,
        json_escape(ram_mode),
        ram_bytes,
        cfg.start,
        uses_json.join(","),
        irq_json_entries.join(","),
    );
    let byte_dirs = asm_byte_directives(&meta_json);

    let mut out: TokenStream = format!(
        "#[::hubris_monolith::__megabin::entrypoint(name = {entry_symbol:?})]\n"
    )
    .parse()
    .unwrap();
    out.extend(fn_stream);

    // Emit zero-Flash / zero-RAM non-ALLOC ELF section `.hubris.tasks`
    let asm_block: TokenStream = format!(
        r#"
        ::core::arch::global_asm!(
            ".pushsection .hubris.tasks,\"\",%progbits",
            {byte_dirs},
            ".popsection",
        );
        "#
    )
    .parse()
    .unwrap();
    out.extend(asm_block);
    out
}

/// Declares the required board/hardware initialization routine executed ONCE
/// in privileged mode on the kernel MSP stack immediately before `start_kernel`.
///
/// The annotated function must have signature `fn() -> hubris_monolith::KernelConfig`.
#[proc_macro_attribute]
pub fn kernel_init(attr: TokenStream, item: TokenStream) -> TokenStream {
    if !attr.is_empty() {
        return compile_error("#[kernel_init] does not accept any arguments");
    }

    let tokens: Vec<TokenTree> = item.clone().into_iter().collect();
    let mut fn_idx = None;
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            TokenTree::Punct(p) if p.as_char() == '#' => {
                i += 2;
                continue;
            }
            TokenTree::Ident(id) if id.to_string() == "fn" => {
                fn_idx = Some(i);
                break;
            }
            _ => i += 1,
        }
    }
    let Some(fn_idx) = fn_idx else {
        return compile_error("#[kernel_init] must be applied to a function");
    };
    let Some(TokenTree::Ident(fn_ident)) = tokens.get(fn_idx + 1) else {
        return compile_error("#[kernel_init] expected function name after `fn`");
    };
    let fn_name = fn_ident.to_string();

    let meta_json = "{\"kind\":\"kernel_init\",\"symbol\":\"__hubris_kernel_init\"}\n";
    let byte_dirs = asm_byte_directives(meta_json);

    let mut out = item;
    let shim: TokenStream = format!(
        r#"
        #[doc(hidden)]
        #[::hubris_monolith::__megabin::entrypoint(name = "__hubris_kernel_init")]
        pub extern "C" fn __hubris_kernel_init_shim(out: *mut ::hubris_monolith::KernelConfig) {{
            let cfg: ::hubris_monolith::KernelConfig = {fn_name}();
            unsafe {{
                out.write(cfg);
            }}
        }}

        ::core::arch::global_asm!(
            ".pushsection .hubris.tasks,\"\",%progbits",
            {byte_dirs},
            ".popsection",
        );
        "#
    )
    .parse()
    .unwrap();
    out.extend(shim);
    out
}

/// Resolves a task's `userlib::TaskId` (generation 0) by its `#[task(name = "...")]` name
/// via a link-time `SHN_ABS` symbol (`__hubris_task_id_<name>`).
///
/// Typos in task names fail cleanly at link time with an undefined symbol error.
#[proc_macro]
pub fn task_id(input: TokenStream) -> TokenStream {
    let tokens: Vec<TokenTree> = input.into_iter().collect();
    if tokens.len() != 1 {
        return compile_error("task_id! expects a single task name string literal, e.g. `task_id!(\"pong\")`");
    }
    let name = match parse_string_lit(&tokens[0]) {
        Ok(s) if valid_ident_name(&s) => s,
        Ok(s) => return compile_error(&format!("invalid task name `{s}`")),
        Err(e) => return compile_error(&e),
    };
    let sym = format!("__hubris_task_id_{name}");
    format!(
        r#"{{
            unsafe extern "C" {{
                static {sym}: u8;
            }}
            let idx = (&raw const {sym}) as usize as u16;
            ::userlib::TaskId::gen0(idx)
        }}"#
    )
    .parse()
    .unwrap()
}
