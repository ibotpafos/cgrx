import { run } from "./api";
export function caller() { const rows = db.query<Row[]>`select 1`; return run(1); }
