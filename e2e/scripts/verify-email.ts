import { fileURLToPath } from 'node:url';
import { Client, type ClientConfig } from 'pg';

export async function setEmailVerified(email: string, db: string | ClientConfig | Client): Promise<number> {
  const client = db instanceof Client ? db : new Client(db);
  await client.connect();

  try {
    const result = await client.query('UPDATE users SET email_verified = true WHERE email = $1', [email]);
    return result.rowCount ?? 0;
  } finally {
    await client.end();
  }
}

// Dev tool (scripts/verify-email.sh): targets the dev DB via DATABASE_URL, not the e2e DB.
async function main() {
  const email = process.argv[2];
  const dbUrl = process.env.DATABASE_URL;

  if (!email || !dbUrl) {
    console.error('Usage: DATABASE_URL=<url> bun e2e/scripts/verify-email.ts <email>');
    process.exitCode = 1;
    return;
  }

  const updatedRows = await setEmailVerified(email, dbUrl);
  console.log(updatedRows);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  await main();
}
