import { ContractError } from "../api/errors";

const MAX_COLLECTION = 100_000;
export const MAX_U32 = 4_294_967_295;
const DECIMAL = /^(0|[1-9][0-9]*)$/;
const IDENTIFIER = /^[A-Za-z0-9._-]{1,128}$/;
const TORRENT_ID = /^t1-[0-9a-f]{32}$/;

export function asRecord(
  value: unknown,
  label: string,
): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new ContractError(`${label} must be an object`);
  }
  return value as Record<string, unknown>;
}

export function array(value: unknown, label: string, maximum = MAX_COLLECTION): unknown[] {
  if (!Array.isArray(value) || value.length > maximum) {
    throw new ContractError(`${label} must be a bounded array`);
  }
  return value;
}

export function string(value: unknown, label: string): string {
  if (typeof value !== "string") {
    throw new ContractError(`${label} must be a string`);
  }
  return value;
}

export function boundedString(
  value: unknown,
  label: string,
  maximum: number,
): string {
  const result = string(value, label);
  if (new TextEncoder().encode(result).byteLength > maximum) {
    throw new ContractError(`${label} exceeds ${maximum} bytes`);
  }
  return result;
}

export function optionalString(
  value: unknown,
  label: string,
  maximum: number,
): void {
  if (value !== undefined && value !== null) {
    boundedString(value, label, maximum);
  }
}

export function optionalDecimal(value: unknown, label: string): void {
  if (value !== undefined && value !== null) decimal(value, label);
}

export function nullableDecimal(value: unknown, label: string): string | null {
  return value === null ? null : decimal(value, label);
}

export function optionalBoolean(value: unknown, label: string): void {
  if (value !== undefined && value !== null) boolean(value, label);
}

export function optionalInteger(value: unknown, label: string, maximum: number): void {
  if (value !== undefined && value !== null) {
    boundedInteger(value, label, 0, maximum);
  }
}

export function decimal(value: unknown, label: string): string {
  const result = string(value, label);
  if (!DECIMAL.test(result) || result.length > 20) {
    throw new ContractError(`${label} must be a bounded canonical decimal`);
  }
  return result;
}

export function identifier(value: unknown, label: string): string {
  const result = string(value, label);
  if (!IDENTIFIER.test(result)) {
    throw new ContractError(`${label} is invalid`);
  }
  return result;
}

export function torrentId(value: unknown): asserts value is string {
  if (typeof value !== "string" || !TORRENT_ID.test(value)) {
    throw new ContractError("torrent ID is invalid");
  }
}

export function boolean(value: unknown, label: string): boolean {
  if (typeof value !== "boolean") {
    throw new ContractError(`${label} must be boolean`);
  }
  return value;
}

export function boundedInteger(
  value: unknown,
  label: string,
  minimum: number,
  maximum: number,
): number {
  if (
    typeof value !== "number" ||
    !Number.isSafeInteger(value) ||
    value < minimum ||
    value > maximum
  ) {
    throw new ContractError(`${label} must be an integer in range`);
  }
  return value;
}

export function oneOf<T extends string>(
  value: unknown,
  label: string,
  choices: readonly T[],
): T {
  const result = string(value, label);
  if (!choices.includes(result as T)) {
    throw new ContractError(`${label} is unknown`);
  }
  return result as T;
}
