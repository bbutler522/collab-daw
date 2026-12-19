import { ConfigError, configFromEnv } from "./config.js";
import { createCollabServer } from "./server.js";

let config;
try {
  config = configFromEnv();
} catch (e) {
  if (e instanceof ConfigError) {
    console.error(e.message);
    process.exit(1);
  }
  throw e;
}
const app = createCollabServer(config);
await app.listen();
console.log(
  `Collab DAW sync server on ${app.url} (auth: ${config.auth.supabaseUrl}, assets: ${
    config.s3 ? `s3://${config.s3.bucket}` : config.dataDir
  })`,
);

for (const signal of ["SIGINT", "SIGTERM"] as const) {
  process.on(signal, async () => {
    // Flushes pending document stores before exiting.
    await app.destroy();
    process.exit(0);
  });
}
