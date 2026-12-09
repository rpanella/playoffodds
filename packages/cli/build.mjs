// Builds the engine's command-line tools into packages/cli/dist (04 §8): the simulation and the TypeScript standings
// tool as bundles for plain `node`, and the native standings engine (crates/) as `standings` (`standings.exe` on
// Windows). The site runs the native one; the TypeScript standings tool stays as the reference its lists are checked
// against. HiGHS (D73) stays out of that bundle and loads from node_modules at run time.
//
// The native engine is compiled here when cargo is there. Where it isn't (the server), the binary comes from the
// release that CI builds for this tree of crates/ (.github/workflows/standings-cli.yml), and this script checks that
// it is that one: `standings-manifest.json` beside it names the tree it was built from and the binary's SHA-256.
//
//   node packages/cli/build.mjs               bundle, and compile the native engine (or check the one that is there)
//   node packages/cli/build.mjs --print-hash  print the hash of the crates/ tree, which names the CI release
//   PODDS_SKIP_RUST_BUILD=1 (or --skip-rust)  never compile: check the binary that is there
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { dirname, join, relative, resolve } from 'node:path';

// Every file the binary is built from: the manifests, the lock file, the sources, the solver's helper script, which is
// built into the binary, and the file that pins its OR-tools version. Tests are not among them, nor is the gate
// (crates/standings-gate), which checks the engine and is no part of it.
function crateFiles(dir, out = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (['target', 'tests', 'standings-gate'].includes(entry.name) || entry.name.startsWith('.')) {
      continue;
    }
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      crateFiles(full, out);
    } else if (/^(Cargo\.toml|Cargo\.lock|requirements\.txt)$|\.(rs|py)$/.test(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

function cratesHash() {
  const root = resolve('crates');
  const files = crateFiles(root)
    .map((path) => ({ path, name: relative(root, path).split('\\').join('/') }))
    .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  const hash = createHash('sha256');
  for (const file of files) {
    const text = readFileSync(file.path, 'utf8').replace(/\r\n/g, '\n');
    hash.update(`file:${file.name}:${Buffer.byteLength(text, 'utf8')}\n`);
    hash.update(text);
    hash.update('\n');
  }
  return hash.digest('hex').slice(0, 16);
}

const sha256 = (path) => createHash('sha256').update(readFileSync(path)).digest('hex');

if (process.argv.includes('--print-hash')) {
  process.stdout.write(`${cratesHash()}\n`);
  process.exit(0);
}

const { build } = await import('esbuild');

await build({
  entryPoints: {
    simulate: 'packages/cli/src/simulate.ts',
    standings: 'packages/cli/src/standings.ts',
  },
  outdir: 'packages/cli/dist',
  outExtension: { '.js': '.mjs' },
  bundle: true,
  platform: 'node',
  format: 'esm',
  target: 'node20',
  legalComments: 'none',
  external: ['highs'],
  logLevel: 'info',
});

const binary = process.platform === 'win32' ? 'standings.exe' : 'standings';
const outDir = resolve('packages/cli/dist');
const outBinary = join(outDir, binary);
const manifestPath = join(outDir, 'standings-manifest.json');
const tree = cratesHash();

function tool(name) {
  const file = process.platform === 'win32' ? `${name}.exe` : name;
  if (spawnSync(file, ['--version'], { stdio: 'ignore' }).status === 0) {
    return file;
  }
  const inHome = join(homedir(), '.cargo', 'bin', file);
  return existsSync(inHome) ? inHome : null;
}

// The binary that is there is the one built from this tree, as its manifest says.
function checkBinary() {
  if (!existsSync(outBinary) || !existsSync(manifestPath)) {
    throw new Error(`No standings engine at ${outBinary} with its manifest: build it with cargo, or fetch the release standings-${tree}`);
  }
  const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
  if (manifest.crates_hash !== tree) {
    throw new Error(`The standings engine at ${outBinary} was built from crates tree ${manifest.crates_hash}, and this one is ${tree}`);
  }
  if (manifest.standings_sha256 !== sha256(outBinary)) {
    throw new Error(`The standings engine at ${outBinary} is not the file its manifest names`);
  }
}

const cargo = process.env.PODDS_SKIP_RUST_BUILD === '1' || process.argv.includes('--skip-rust') ? null : tool('cargo');
if (!cargo) {
  checkBinary();
  console.log(`  ${join('packages/cli/dist', binary)} (built elsewhere from crates tree ${tree})`);
  process.exit(0);
}

const env = { ...process.env };
if (dirname(cargo) !== '.') {
  const pathKey = Object.keys(env).find((key) => key.toLowerCase() === 'path') ?? 'PATH';
  env[pathKey] = `${dirname(cargo)}${process.platform === 'win32' ? ';' : ':'}${env[pathKey] ?? ''}`;
}
// The GNU toolchain on Windows wants a dlltool. Without one on the path, the toolchain's own llvm-ar does the job
// under that name.
if (process.platform === 'win32' && !env.CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS && spawnSync('dlltool.exe', ['--version'], { env, stdio: 'ignore' }).status !== 0) {
  const rustc = tool('rustc');
  const host = rustc ? (spawnSync(rustc, ['-vV'], { env, encoding: 'utf8' }).stdout ?? '') : '';
  if (host.includes('host: x86_64-pc-windows-gnu')) {
    const sysroot = spawnSync(rustc, ['--print', 'sysroot'], { env, encoding: 'utf8' }).stdout?.trim();
    const llvmAr = sysroot ? join(sysroot, 'lib', 'rustlib', 'x86_64-pc-windows-gnu', 'bin', 'llvm-ar.exe') : null;
    if (llvmAr && existsSync(llvmAr)) {
      const shim = join(tmpdir(), 'llvm-dlltool.exe');
      if (!existsSync(shim)) {
        copyFileSync(llvmAr, shim);
      }
      env.CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS = `-C dlltool=${shim}`;
    }
  }
}

const built = spawnSync(cargo, ['build', '--release', '--locked', '--manifest-path', 'crates/Cargo.toml', '-p', 'standings-cli'], { env, stdio: 'inherit' });
if (built.status !== 0) {
  process.exit(built.status ?? 1);
}
const targetDir = env.CARGO_TARGET_DIR ? resolve(env.CARGO_TARGET_DIR) : resolve('crates/target');
mkdirSync(outDir, { recursive: true });
copyFileSync(join(targetDir, 'release', binary), outBinary);
writeFileSync(manifestPath, `${JSON.stringify({ crates_hash: tree, standings_sha256: sha256(outBinary) }, null, 2)}\n`);
console.log(`  ${join('packages/cli/dist', binary)} (crates tree ${tree})`);
