import { mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createClient } from '@libsql/client';
import { and, asc, eq, sql } from 'drizzle-orm';
import { drizzle } from 'drizzle-orm/libsql';
import { integer, sqliteTable, text } from 'drizzle-orm/sqlite-core';
import seed from '../../.generated/picks-v1.json';

export type Pick = (typeof seed.picks)[number];

const entries = sqliteTable('picks', {
  reference: text().primaryKey(),
  name: text().notNull(),
  publisher: text().notNull(),
  description: text().notNull(),
  format: text().notNull(),
  position: integer().notNull(),
  payload: text({ mode: 'json' }).notNull().$type<Pick>(),
});

async function openDatabase() {
  const location = process.env.MICO_DATABASE_URL;
  if (!location) mkdirSync('.data', { recursive: true });
  const client = createClient({
    url: location ?? pathToFileURL(resolve('.data/picks.sqlite')).href,
    authToken: process.env.MICO_DATABASE_TOKEN,
  });
  const db = drizzle(client);
  await db.run(sql`
    CREATE TABLE IF NOT EXISTS picks (
      reference TEXT PRIMARY KEY,
      name TEXT NOT NULL,
      publisher TEXT NOT NULL,
      description TEXT NOT NULL,
      format TEXT NOT NULL,
      position INTEGER NOT NULL,
      payload TEXT NOT NULL
    )
  `);
  // This table is the published projection of the reviewed Rust catalog.
  const rows = seed.picks.map((pick, position) => ({
    reference: pick.reference,
    name: pick.name,
    publisher: pick.publisher,
    description: pick.description,
    format: pick.reference.split(':', 1)[0],
    position,
    payload: pick,
  }));
  await db.transaction(async (tx) => {
    await tx.delete(entries);
    if (rows.length > 0) await tx.insert(entries).values(rows);
  });
  return db;
}

let database: ReturnType<typeof openDatabase> | undefined;

export async function catalog(query = '', format = '') {
  database ??= openDatabase().catch((error) => {
    database = undefined;
    throw error;
  });
  const db = await database;
  const rows = await db.select({ pick: entries.payload }).from(entries).where(and(
    format ? eq(entries.format, format) : undefined,
    query ? sql`instr(lower(${entries.name} || ' ' || ${entries.publisher} || ' ' ||
      ${entries.description} || ' ' || ${entries.reference}), lower(${query})) > 0` : undefined,
  )).orderBy(asc(entries.position));
  return { version: seed.version, picks: rows.map(({ pick }) => pick) };
}
