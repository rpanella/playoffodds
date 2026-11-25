// A stand-in for `standings.mjs scenarios-worker` in parallel.test.ts: answers each job by its first team's name.
//   crash: exits mid-job; hang: never answers; invalid: fails as bad input; anything else: an output naming it.
const inputs = new Set();
process.on('message', (m) => {
  if (m.type === 'input') return void inputs.add(m.key);
  const team = m.teams[0];
  if (team === 'crash') process.exit(3);
  if (team === 'hang') return;
  const reply = (r) => process.send({ type: 'result', id: m.id, ms: 1, ...r });
  if (!inputs.has(m.key)) return reply({ output: null, error: 'no input', invalid: false });
  if (team === 'invalid') return reply({ output: null, error: 'bad input', invalid: true });
  setTimeout(() => reply({ output: { scenarios: [], team, total: m.options.totalTimeLimitMs ?? null }, error: null, invalid: false }), 5);
});
process.on('disconnect', () => process.exit(0));
process.send({ type: 'ready' });
