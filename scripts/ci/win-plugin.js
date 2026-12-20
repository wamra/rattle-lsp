// Runs on the Windows VM (see scripts/ci/win-plugin.ps1). Starts the plugin's
// bin/rattle-lsp the way Claude Code starts a language server (Node
// child_process.spawn, shell: false, the extensionless path), runs a stdio
// handshake, and prints the executable of the process the launcher started.
// Usage: node win-plugin.js PLUGIN_BIN_RATTLE_LSP VERSION PWSH EXPECTED_ARCH
const { spawn, execFileSync } = require('child_process');
const [, , target, version, pwsh, expected] = process.argv;
let failed = 0;
const check = (name, ok, detail) => {
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${ok ? '' : ' :: ' + detail}`);
  if (!ok) failed++;
};
const frame = (o) => {
  const b = Buffer.from(JSON.stringify(o), 'utf8');
  return Buffer.concat([Buffer.from(`Content-Length: ${b.length}\r\n\r\n`), b]);
};
const children = (pid) => {
  const out = execFileSync(pwsh, ['-NoProfile', '-Command',
    `Get-CimInstance Win32_Process -Filter "ParentProcessId=${pid}" | % { $_.ExecutablePath }`], { encoding: 'utf8' });
  return out.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
};
const run = (args, { stdin } = {}) => new Promise((resolve) => {
  let c;
  try { c = spawn(target, args, { shell: false }); } catch (e) { return resolve({ error: e.code || String(e) }); }
  let out = Buffer.alloc(0), err = '';
  c.stdout.on('data', (d) => (out = Buffer.concat([out, d])));
  c.stderr.on('data', (d) => (err += d));
  c.on('error', (e) => resolve({ error: e.code || String(e) }));
  c.on('close', (code) => resolve({ code, out: out.toString('utf8'), err }));
  if (stdin) c.stdin.end(stdin); else c.stdin.end();
});

(async () => {
  let r = await run(['--version']);
  check('spawn bin/rattle-lsp --version', r.code === 0 && r.out.trim() === `rattle-lsp ${version}`, JSON.stringify(r));
  r = await run(['bogus']);
  check('exit code of the real binary is passed on (bogus argument: 2)', r.code === 2, JSON.stringify(r));

  // Handshake, with a look at the child process while the server is up.
  const c = spawn(target, ['serve'], { shell: false });
  let out = Buffer.alloc(0), err = '';
  c.stdout.on('data', (d) => (out = Buffer.concat([out, d])));
  c.stderr.on('data', (d) => (err += d));
  const closed = new Promise((res) => c.on('close', (code) => res(code)));
  c.stdin.write(frame({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { processId: null, rootUri: null, capabilities: {} } }));
  const deadline = Date.now() + 20000;
  while (!out.toString().includes('"capabilities"') && Date.now() < deadline) await new Promise((r2) => setTimeout(r2, 100));
  check('initialize answered through the launcher', out.toString().includes('"capabilities"'), err + out.toString());
  const kids = children(c.pid);
  console.log(`launcher pid ${c.pid}; child executables: ${kids.join('; ') || '(none)'}`);
  check(`launcher started rattle-lsp-windows-${expected}.exe`, kids.length === 1 && kids[0].toLowerCase().endsWith(`rattle-lsp-windows-${expected}.exe`), kids.join(';'));
  c.stdin.write(frame({ jsonrpc: '2.0', id: 2, method: 'shutdown', params: null }));
  c.stdin.write(frame({ jsonrpc: '2.0', method: 'exit', params: null }));
  c.stdin.end();
  const code = await Promise.race([closed, new Promise((res) => setTimeout(() => res('timeout'), 15000))]);
  check('shutdown and exit: launcher exits 0', code === 0, String(code));
  check('stdout holds only protocol frames', out.toString().startsWith('Content-Length: ') && (out.toString().match(/Content-Length: /g) || []).length === 2, out.toString().slice(0, 200));

  // The client kills the launcher: the server must not stay behind.
  const k = spawn(target, ['serve'], { shell: false });
  k.stdout.on('data', () => {});
  k.stdin.write(frame({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { processId: null, rootUri: null, capabilities: {} } }));
  await new Promise((r2) => setTimeout(r2, 2000));
  const before = children(k.pid);
  k.kill();
  k.stdin.destroy();
  await new Promise((r2) => setTimeout(r2, 3000));
  const left = before.length ? execFileSync(pwsh, ['-NoProfile', '-Command', `(Get-Process -Name 'rattle-lsp-windows-*' -ErrorAction SilentlyContinue | Measure-Object).Count`], { encoding: 'utf8' }).trim() : 'n/a';
  check('killing the launcher leaves no server process behind', left === '0', `${left} rattle-lsp-windows process(es) left`);
  process.exit(failed ? 1 : 0);
})();
