/** When the catalog supplies explicit variants, offer them at the alias's position. */
export function creationModels(models: string[], preferVariants: boolean): string[] {
  if (!preferVariants) return models;
  const selections = models.flatMap(model => {
    const variants = models.filter(candidate => candidate.startsWith(`${model}$`));
    return variants.length ? variants : [model];
  });
  return [...new Set(selections)];
}
