use super::*;
#[cfg(test)]
#[path = "compiler_tests.rs"]
mod tests;

pub fn validate_source(source: &str) -> io::Result<()> {
    compile_workflow(source).map(|_| ())
}

pub(super) const TYPESCRIPT_DRIVER: &str = r#"
const fs = require('fs');
const ts = require(process.argv[1]);
const sourcePath = process.argv[2];
const facadePath = process.argv[3];
const source = fs.readFileSync(sourcePath, 'utf8');
const typecheckSource = source.replace(/\bglobalThis\./g, 'workflowGlobal.');
fs.writeFileSync(sourcePath + '.typecheck.ts', typecheckSource);
const options = {
  strict: true,
  target: ts.ScriptTarget.ES2020,
  module: ts.ModuleKind.ESNext,
  lib: ['lib.es2020.d.ts'],
  // Nothing from the machine: installed @types would let newer language in.
  types: [],
  noEmit: true,
  skipLibCheck: true,
};
const typecheckPath = require('path').resolve(sourcePath + '.typecheck.ts');
const program = ts.createProgram([typecheckPath, facadePath], options);
const diagnostics = ts.getPreEmitDiagnostics(program).filter(d => !d.file || d.file.fileName === typecheckPath);
if (diagnostics.length) {
  const host = { getCanonicalFileName: f => f, getCurrentDirectory: () => require('path').dirname(typecheckPath), getNewLine: () => '\n' };
  process.stderr.write(ts.formatDiagnostics(diagnostics, host));
  process.exit(2);
}
const parsed = program.getSourceFile(typecheckPath);
const checker = program.getTypeChecker();
const facadeCalls = new Set(['ask','agent','mcp','deliver','callback','sleep','wait','git','herder','log','phase','now','decide','step','artifact','report','exec']);
const bareStepCalls = [];
const isFacadeSymbol = identifier => {
  const symbol = checker.getSymbolAtLocation(identifier);
  return symbol?.declarations?.some(declaration => declaration.getSourceFile().fileName === facadePath) ?? false;
};
const inspectedStepBodies = new Set();
const inspectStepBody = body => {
  if (inspectedStepBodies.has(body)) return;
  inspectedStepBodies.add(body);
  const visit = node => {
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && facadeCalls.has(node.expression.text) && isFacadeSymbol(node.expression)) {
      const pos = parsed.getLineAndCharacterOfPosition(node.expression.getStart(parsed));
      bareStepCalls.push(`${sourcePath}:${pos.line + 1}:${pos.character + 1} ${node.expression.text}() inside step body; use s.${node.expression.text}()`);
    }
    ts.forEachChild(node, visit);
  };
  visit(body);
};
const unwrapCallback = expression => {
  while (expression && (ts.isParenthesizedExpression(expression) || ts.isAsExpression(expression)
      || ts.isTypeAssertionExpression(expression) || ts.isSatisfiesExpression(expression)
      || ts.isNonNullExpression(expression))) expression = expression.expression;
  return expression;
};
const namedStepBody = identifier => {
  const visited = new Set();
  let expression = identifier;
  // An immutable local alias chain is enough to establish exactly one body.
  // Do not inspect a similarly named symbol from another scope or source file.
  for (let hops = 0; hops < 64; hops++) {
    expression = unwrapCallback(expression);
    if (ts.isArrowFunction(expression) || ts.isFunctionExpression(expression)) return expression.body;
    if (!ts.isIdentifier(expression)) return undefined;
    const symbol = checker.getSymbolAtLocation(expression);
    if (!symbol || visited.has(symbol)) return undefined;
    visited.add(symbol);
    const declarations = symbol.declarations ?? [];
    if (!declarations.length || declarations.some(declaration => declaration.getSourceFile() !== parsed)) return undefined;
    const functions = declarations.filter(declaration => ts.isFunctionDeclaration(declaration) && declaration.body);
    if (functions.length === 1) return functions[0].body;
    if (declarations.length !== 1) return undefined;
    const declaration = declarations[0];
    if (!ts.isVariableDeclaration(declaration) || !declaration.initializer
        || !ts.isVariableDeclarationList(declaration.parent)
        || !(declaration.parent.flags & ts.NodeFlags.Const)) return undefined;
    expression = declaration.initializer;
  }
  return undefined;
};
const findSteps = node => {
  if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === 'step' && isFacadeSymbol(node.expression)) {
    const callback = unwrapCallback(node.arguments[node.arguments.length - 1]);
    if (callback && (ts.isArrowFunction(callback) || ts.isFunctionExpression(callback))) inspectStepBody(callback.body);
    else if (callback && ts.isIdentifier(callback)) {
      const body = namedStepBody(callback);
      if (body) inspectStepBody(body);
      else {
        const pos = parsed.getLineAndCharacterOfPosition(callback.getStart(parsed));
        bareStepCalls.push(`${sourcePath}:${pos.line + 1}:${pos.character + 1} cannot verify named step callback; use a local function declaration, const callback, or inline function`);
      }
    }
  }
  ts.forEachChild(node, findSteps);
};
findSteps(parsed);
if (bareStepCalls.length) {
  process.stderr.write(bareStepCalls.join('\n') + '\n');
  process.exit(2);
}
const limitsDeclaration = ts.createSourceFile(sourcePath, source, ts.ScriptTarget.ES2020, true).statements.find(s => ts.isVariableStatement(s)
  && s.modifiers?.some(m => m.kind === ts.SyntaxKind.ExportKeyword)
  && s.declarationList.declarations.some(d => ts.isIdentifier(d.name) && d.name.text === 'limits'));
const instrumented = limitsDeclaration
  ? source.slice(0, limitsDeclaration.end) + '\nif (limits && Number.isSafeInteger(limits.cpuMs) && limits.cpuMs >= 0) __setCpuLimit(limits.cpuMs);\n' + source.slice(limitsDeclaration.end)
  : source;
const runnable = instrumented
  .replace(/export\s+default\s+/g, 'globalThis.main = ')
  .replace(/export\s+(?=(const|let|var|function|async|class|type|interface|enum)\b)/g, '');
process.stdout.write(ts.transpileModule(runnable, {
  compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.None },
}).outputText);
"#;

pub(super) fn typescript_module() -> Option<PathBuf> {
    if let Some(bundle) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|directory| directory.join("typescript")))
        .filter(|bundle| bundle.is_dir())
    {
        let path = bundle.join("lib/typescript.js");
        return path.is_file().then_some(path);
    }
    let configured = std::env::var_os("AGENT_HERDER_TYPESCRIPT_MODULE").map(PathBuf::from);
    let discovered = std::env::current_dir().ok().into_iter().flat_map(|dir| {
        dir.ancestors()
            .map(|ancestor| ancestor.join("node_modules/typescript/lib/typescript.js"))
            .collect::<Vec<_>>()
    });
    first_present(configured.into_iter().chain(discovered), |path| {
        path.is_file()
    })
}

/// A stale override must not hide a compiler that is there.
fn first_present(
    candidates: impl Iterator<Item = PathBuf>,
    present: impl Fn(&std::path::Path) -> bool,
) -> Option<PathBuf> {
    let mut candidates = candidates;
    candidates.find(|path| present(path))
}

pub fn compile_workflow(source: &str) -> io::Result<String> {
    if let Some(message) = preflight(source) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }
    let module = typescript_module().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "TypeScript compiler is unavailable: check the release bundle or, for a source build, set AGENT_HERDER_TYPESCRIPT_MODULE",
        )
    })?;
    let directory = tempfile::tempdir()?;
    let source_path = directory.path().join("workflow.ts");
    let facade_path = directory.path().join("workflow-facade.d.ts");
    fs::write(&source_path, source)?;
    fs::write(&facade_path, FACADE_DTS)?;
    let output = Command::new("node")
        .arg("-e")
        .arg(TYPESCRIPT_DRIVER)
        .arg(&module)
        .arg(&source_path)
        .arg(&facade_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("could not run Node for the workflow compiler: {error}"),
            )
        })?;
    if !output.status.success() {
        // The driver reports positions relative to its temporary directory: the author sees workflow.ts lines.
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            if detail.is_empty() {
                "workflow typecheck failed".into()
            } else {
                detail
            },
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn preflight(source: &str) -> Option<&'static str> {
    for (needle, message) in [
        (
            "Date.now",
            "Date.now is unavailable in workflows; use now()",
        ),
        ("Math.random", "Math.random is unavailable in workflows"),
        (
            "setTimeout",
            "timers are unavailable in workflows; use sleep()",
        ),
        (
            "setInterval",
            "timers are unavailable in workflows; use sleep()",
        ),
    ] {
        if source.contains(needle) {
            return Some(message);
        }
    }
    None
}
