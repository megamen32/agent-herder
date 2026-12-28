import { connect } from "node:net";
const [sock] = process.argv.slice(2); const i = process.argv.indexOf("--client-id");
const s = connect(sock); s.write(JSON.stringify({ hello: i > 0 ? process.argv[i + 1] : "x" }) + "\n");
process.stdin.pipe(s); s.pipe(process.stdout); s.on("close", () => process.exit(0)); s.on("error", () => process.exit(1));
