// The tests read files and so need Node's types, which tsconfig's `types: []` leaves out.
// vitest's config types bring them along.
import "vitest/config";
