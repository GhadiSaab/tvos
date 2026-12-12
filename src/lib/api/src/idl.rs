//! The interfaces' IDL (`api/*.varlink`), compiled in so services can
//! answer `GetInterfaceDescription`, and a small reader of it for the tests
//! that hold the Rust types to it (decision 0039).

pub const LIFECYCLE: &str = include_str!("../../../../api/org.matte.lifecycle.v1.varlink");
pub const UI: &str = include_str!("../../../../api/org.matte.ui.v1.varlink");
pub const STORAGE: &str = include_str!("../../../../api/org.matte.storage.v1.varlink");
pub const APPD: &str = include_str!("../../../../api/org.matte.appd.v1.varlink");
pub const SERVICE: &str = include_str!("../../../../api/org.matte.service.v1.varlink");
pub const PLAYER: &str = include_str!("../../../../api/org.matte.player.v1.varlink");
pub const MUSIC: &str = include_str!("../../../../api/org.matte.music.v1.varlink");
pub const CONTENT: &str = include_str!("../../../../api/org.matte.content.v1.varlink");
pub const NOTIFY: &str = include_str!("../../../../api/org.matte.notify.v1.varlink");
pub const APPS: &str = include_str!("../../../../api/org.matte.apps.v1.varlink");
pub const UPDATE: &str = include_str!("../../../../api/org.matte.update.v1.varlink");
pub const AUDIO: &str = include_str!("../../../../api/org.matte.audio.v1.varlink");

pub const VARLINK_SERVICE: &str = "interface org.varlink.service
method GetInfo() -> (vendor: string, product: string, version: string, url: string, interfaces: []string)
method GetInterfaceDescription(interface: string) -> (description: string)
error InterfaceNotFound (interface: string)
error MethodNotFound (method: string)
error MethodNotImplemented (method: string)
error InvalidParameter (parameter: string)
error PermissionDenied ()
error ExpectedMore ()
";

/// What the tests need of an interface: its name, and for each method,
/// type and error the names of its fields.
#[derive(Debug, Default)]
pub struct Interface {
    pub name: String,
    /// method -> (input fields, output fields)
    pub methods: Vec<(String, Vec<String>, Vec<String>)>,
    pub types: Vec<(String, Vec<String>)>,
    pub errors: Vec<(String, Vec<String>)>,
}

impl Interface {
    pub fn method(&self, name: &str) -> Option<&(String, Vec<String>, Vec<String>)> {
        self.methods.iter().find(|m| m.0 == name)
    }
    pub fn error(&self, name: &str) -> Option<&(String, Vec<String>)> {
        self.errors.iter().find(|e| e.0 == name)
    }
    pub fn type_fields(&self, name: &str) -> Option<&Vec<String>> {
        self.types.iter().find(|t| t.0 == name).map(|t| &t.1)
    }
}

/// The field names of a `( a: x, b: (p, q), c: ?y )` list.
fn fields(s: &str) -> Vec<String> {
    let inner = s.trim().trim_start_matches('(').trim_end_matches(')');
    let mut out = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    for ch in inner.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch)
            }
            ')' => {
                depth -= 1;
                cur.push(ch)
            }
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    out.push(cur);
    out.into_iter()
        .filter_map(|f| f.split(':').next().map(|n| n.trim().to_string()))
        .filter(|n| !n.is_empty())
        .collect()
}

/// Read an IDL: comments dropped, declarations joined across lines.
pub fn parse(text: &str) -> Interface {
    let mut joined = String::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if ["interface ", "type ", "method ", "error "]
            .iter()
            .any(|k| line.starts_with(k))
        {
            joined.push('\n');
        } else {
            joined.push(' ');
        }
        joined.push_str(line);
    }
    let mut i = Interface::default();
    for decl in joined.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (kw, rest) = decl.split_once(' ').unwrap_or((decl, ""));
        match kw {
            "interface" => i.name = rest.trim().to_string(),
            "method" => {
                let (name, sig) = rest.split_once('(').unwrap_or((rest, ""));
                let sig = format!("({sig}");
                let (input, output) = sig.split_once("->").unwrap_or((&sig, "()"));
                i.methods
                    .push((name.trim().to_string(), fields(input), fields(output)));
            }
            "type" | "error" => {
                let (name, body) = rest.split_once(' ').unwrap_or((rest, "()"));
                let entry = (name.trim().to_string(), fields(body));
                if kw == "type" {
                    i.types.push(entry);
                } else {
                    i.errors.push(entry);
                }
            }
            _ => {}
        }
    }
    i
}
