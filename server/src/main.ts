import { configFromEnv } from "./config.js";
import { createCollabServer } from "./server.js";

const config = configFromEnv();
const app = createCollabServer(config);
await app.listen();
console.log(
  `Collab DAW sync server on ${app.url} (assets: ${config.s3 ? `s3://${config.s3.bucket}` : config.dataDir}` +
    `${config.token ? "" : ", no token: development only"})`,
);

for (const signal of ["SIGINT", "SIGTERM"] as const) {
  process.on(signal, async () => {
    // Flushes pending document stores before exiting.
    await app.destroy();
    process.exit(0);
  });
}
