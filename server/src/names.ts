// Validation for names that end up in file paths and object keys.

/** Project (document) names: also used as file names on the server. */
export const PROJECT_NAME = /^[A-Za-z0-9_-]{1,64}$/;

/** Lowercase hex SHA-256. */
export const SHA256_HEX = /^[0-9a-f]{64}$/;

export const isProjectName = (s: string) => PROJECT_NAME.test(s);
export const isSha256 = (s: string) => SHA256_HEX.test(s);
