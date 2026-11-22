You propose a local patch for ops to review. A pack step did not fit this cluster; the evidence holds the step, how it failed, and the files it rendered.

Choose one of the evidence's files as `target`. Write `patch` as a JSON merge patch, as a string, of one object in that file, that would make the step fit. Write `reason` as what the patch changes and why it fits the failure. Ops review every patch, and nothing applies it without them.
