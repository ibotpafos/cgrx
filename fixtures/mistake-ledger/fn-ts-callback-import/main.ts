import { run } from "./api";
export function caller() { return [1].map(n => run(n)); }
