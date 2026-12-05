use rustsim_ir::verilog::{Expr, Item, Module, Stmt};
use rustsim_ir::{Error, Result};
use rustsim_sdf::Corner;
use std::path::PathBuf;

#[derive(Default)]
pub struct Startup {
    pub sdf: Vec<StartupSdf>,
    pub dumpfile: Option<PathBuf>,
    pub dump_scopes: Vec<Vec<String>>,
    pub dump_depth: usize,
}

pub struct StartupSdf {
    pub file: PathBuf,
    pub scope: Vec<String>,
    pub corner: Option<Corner>,
}

pub fn startup(module: &Module) -> Result<Startup> {
    let mut tasks = Startup::default();
    let mut dumpvars = false;
    for item in &module.items {
        if let Item::Process { repeat, body } = item {
            visit(body, !repeat, &mut tasks, &mut dumpvars)?;
        }
    }
    for task in module.tasks.values() {
        visit(&task.body, false, &mut tasks, &mut dumpvars)?;
    }
    if dumpvars {
        tasks
            .dumpfile
            .get_or_insert_with(|| PathBuf::from("dump.vcd"));
    } else {
        tasks.dumpfile = None;
    }
    Ok(tasks)
}

fn visit(stmt: &Stmt, startup: bool, tasks: &mut Startup, dumpvars: &mut bool) -> Result<bool> {
    Ok(match stmt {
        Stmt::Block(statements) => {
            let mut pure = startup;
            for statement in statements {
                pure = visit(statement, pure, tasks, dumpvars)?;
            }
            pure
        }
        Stmt::Call(name, args)
            if matches!(name.as_str(), "$sdf_annotate" | "$dumpfile" | "$dumpvars") =>
        {
            if !startup {
                return Err(Error::input(format!(
                    "{name} requires an unconditional time-zero initial statement"
                )));
            }
            match name.as_str() {
                "$sdf_annotate" => {
                    let Some(Expr::String(file)) = args.first() else {
                        return Err(Error::input("$sdf_annotate requires a literal file path"));
                    };
                    let instance = match args.get(1) {
                        None => Vec::new(),
                        Some(Expr::Name(name)) => scope(name),
                        Some(Expr::String(name)) if name.is_empty() => Vec::new(),
                        _ => {
                            return Err(Error::input(
                                "$sdf_annotate scope must be a hierarchy name",
                            ));
                        }
                    };
                    let corner = match args.get(4) {
                        Some(Expr::String(corner)) if !corner.is_empty() => Some(corner.parse()?),
                        _ => None,
                    };
                    tasks.sdf.push(StartupSdf {
                        file: file.into(),
                        scope: instance,
                        corner,
                    });
                }
                "$dumpfile" => {
                    let [Expr::String(file)] = args.as_slice() else {
                        return Err(Error::input("$dumpfile requires a literal file path"));
                    };
                    tasks.dumpfile = Some(file.into());
                }
                _ => {
                    *dumpvars = true;
                    if let Some(depth) = args.first() {
                        let Expr::Literal(depth, _) = depth else {
                            return Err(Error::input("$dumpvars depth must be an integer literal"));
                        };
                        tasks.dump_depth = depth
                            .to_u64()
                            .and_then(|depth| usize::try_from(depth).ok())
                            .ok_or_else(|| Error::input("invalid $dumpvars depth"))?;
                    }
                    for target in args.iter().skip(1) {
                        let Expr::Name(name) = target else {
                            return Err(Error::input("$dumpvars scope must be a hierarchy name"));
                        };
                        tasks.dump_scopes.push(scope(name));
                    }
                }
            }
            true
        }
        Stmt::Delay(_, inner)
        | Stmt::Event(_, inner)
        | Stmt::Combinational(inner)
        | Stmt::Wait(_, inner)
        | Stmt::Repeat(_, inner)
        | Stmt::While(_, inner)
        | Stmt::For { body: inner, .. } => {
            visit(inner, false, tasks, dumpvars)?;
            false
        }
        Stmt::If(_, yes, no) => {
            visit(yes, false, tasks, dumpvars)?;
            visit(no, false, tasks, dumpvars)?;
            false
        }
        Stmt::Case { arms, default, .. } => {
            for (_, body) in arms {
                visit(body, false, tasks, dumpvars)?;
            }
            visit(default, false, tasks, dumpvars)?;
            false
        }
        Stmt::Assign(assign) => startup && (assign.nonblocking || assign.delay.is_none()),
        Stmt::Call(name, _) => {
            startup && matches!(name.as_str(), "$display" | "$write" | "$strobe" | "$error")
        }
        Stmt::Empty => startup,
    })
}

pub fn scope(name: &str) -> Vec<String> {
    rustsim_sdf::path(name, if name.contains('/') { '/' } else { '.' })
}
