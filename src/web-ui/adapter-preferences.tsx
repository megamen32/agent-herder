/** Adapter IDs are opaque addresses, including in preferences and policy documents. */
export function validAdapterId(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 128 &&
    value.trim() === value && !/[\u0000-\u001f\u007f]/u.test(value) &&
    !Object.hasOwn(Object.prototype, value) && value !== "prototype";
}
