// Tessel was called Broger. A BROGER_ variable that a user or a script still
// sets is read under its TESSEL_ name, unless that name is set too. The entry
// imports this module first, before any module of the core reads process.env.
// It imports nothing, so it runs before the core's modules load.
for (const [key, value] of Object.entries(process.env)) {
  if (!key.startsWith('BROGER_') || value === undefined) continue;
  const name = `TESSEL_${key.slice('BROGER_'.length)}`;
  if (process.env[name] === undefined) process.env[name] = value;
}

export {};
