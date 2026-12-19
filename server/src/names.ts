// Validation for names that end up in queries, file paths and object keys.

/** Project ids are the uuid primary keys of the projects table. */
export const PROJECT_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** Lowercase hex SHA-256. */
export const SHA256_HEX = /^[0-9a-f]{64}$/;

export const isProjectId = (s: string) => PROJECT_ID.test(s);
export const isSha256 = (s: string) => SHA256_HEX.test(s);
