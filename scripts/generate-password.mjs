#!/usr/bin/env node

import { randomInt } from "node:crypto";

const length = Number(process.argv[2] ?? 24);
if (!Number.isInteger(length) || length < 12 || length > 128) {
  console.error("Usage: npm run global-data:password [-- 12..128]");
  process.exit(1);
}

// Deliberately omit visually ambiguous characters. One character from every
// group is guaranteed, then a Fisher-Yates shuffle removes predictable order.
const groups = [
  "ABCDEFGHJKLMNPQRSTUVWXYZ",
  "abcdefghijkmnopqrstuvwxyz",
  "23456789",
  "!@#$%^&*-_=+",
];
const alphabet = groups.join("");
const password = groups.map((group) => group[randomInt(group.length)]);
while (password.length < length) password.push(alphabet[randomInt(alphabet.length)]);
for (let index = password.length - 1; index > 0; index -= 1) {
  const other = randomInt(index + 1);
  [password[index], password[other]] = [password[other], password[index]];
}
const generated = password.join("");
console.log("# Self-service registration must be enabled (ALLOW_REGISTRATION=true) for this to work;");
console.log("# set it in your server-side .env and redeploy before running the command below.");
console.log("# Replace YOUR_EMAIL before running. This command contains the generated password.");
console.log("curl -X POST 'https://taskitty.urage.net/v1/auth/register' \\");
console.log("  -H 'content-type: application/json' \\");
console.log(`  -d '{"email":"YOUR_EMAIL","password":"${generated}"}'`);
