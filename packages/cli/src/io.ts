import { readFileSync, writeFileSync } from 'node:fs';
import { gunzipSync } from 'node:zlib';
import { InputError } from '@playoffodds/standings';

/**
 * The command's input: the file `path` when given (`--in`: a run of hours reads and writes only at its start and end,
 * so its caller needn't keep pipes flowing meanwhile), otherwise stdin.
 */
export async function readInputJson<T>(path?: string): Promise<T> {
  let text: string;
  if (path === undefined) {
    const chunks: Buffer[] = [];
    for await (const chunk of process.stdin) chunks.push(chunk as Buffer);
    text = Buffer.concat(chunks).toString('utf8');
  } else {
    try {
      text = readFileSync(path, 'utf8');
    } catch (e) {
      throw new InputError(`can't read ${path}: ${(e as Error).message}`);
    }
  }
  try {
    return JSON.parse(text) as T;
  } catch (e) {
    throw new InputError(`${path ?? 'stdin'} is not valid JSON: ${(e as Error).message}`);
  }
}

/** A JSON file, gzipped when its name ends in `.gz` (as the site keeps its inputs and outputs). */
export function readJsonFile<T>(path: string): T {
  try {
    const bytes = readFileSync(path);
    return JSON.parse((path.endsWith('.gz') ? gunzipSync(bytes) : bytes).toString('utf8')) as T;
  } catch (e) {
    throw new InputError(`can't read ${path}: ${(e as Error).message}`);
  }
}

/**
 * Run a command: JSON result on stdout; or, with `out` (`--out`), the result in that file and `summary` of it on
 * stdout, so a caller that only needs the summary never has to read a large result. On failure a JSON error on
 * stderr, exit 2 for bad input, 1 otherwise.
 */
export async function run<T>(main: () => Promise<T>, out?: string, summary?: (result: T) => unknown): Promise<void> {
  try {
    const result = await main();
    if (out === undefined) process.stdout.write(JSON.stringify(result) + '\n');
    else {
      writeFileSync(out, JSON.stringify(result) + '\n');
      process.stdout.write(JSON.stringify(summary?.(result) ?? {}) + '\n');
    }
  } catch (e) {
    const input = e instanceof InputError;
    process.stderr.write(JSON.stringify({ error: input ? 'invalid_input' : 'internal_error', message: (e as Error).message }) + '\n');
    process.exitCode = input ? 2 : 1;
  }
}
