/*
 * oopsie_carve.h: the C side of Oopsie's carving engine.
 *
 * Copyright (C) 2026 the Oopsie contributors. GPL-3.0-or-later.
 *
 * Runs PhotoRec's carve passes over a source that Rust reads for us. The source is read-only:
 * the disk this builds refuses every write. Each carved file is staged in `stage_dir` (which
 * the caller has checked is not on the source), then reported through `on_file` with its byte
 * runs on the source, so the caller can index it and delete the staged copy.
 */
#ifndef OOPSIE_CARVE_H
#define OOPSIE_CARVE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct oopsie_run {
  uint64_t offset; /* byte offset on the source */
  uint64_t len;    /* length in bytes */
} oopsie_run;

typedef struct oopsie_carve_cfg {
  void *ctx;
  /* Read `count` bytes at `offset`. Returns the bytes read, or -1 on a read error. */
  int (*read)(void *ctx, void *buf, unsigned int count, uint64_t offset);
  uint64_t size;            /* source size in bytes */
  unsigned int sector_size; /* 512 for most media */
  const char *stage_dir;    /* staging folder prefix; files go in "<stage_dir>.<n>/" */
  /* Called after each file is carved and closed. `path` is the staged copy. */
  void (*on_file)(void *ctx, const char *path, const char *ext, uint64_t size,
                  const oopsie_run *runs, unsigned int nruns);
  /* Called as the scan moves. Return non-zero to stop. Blocking here pauses the scan. */
  int (*on_progress)(void *ctx, unsigned int pass, uint64_t offset, uint64_t total,
                     unsigned int files);
  /* Comma-separated extensions to look for ("jpg,cr2,mov"), or NULL for PhotoRec's defaults. */
  const char *only_types;
  int keep_corrupted; /* keep files that fail PhotoRec's checks */
} oopsie_carve_cfg;

/* Runs every pass. Returns 0 when finished, 1 when stopped, negative on an error. */
int oopsie_carve(const oopsie_carve_cfg *cfg);

/* Number of file types the engine knows. */
unsigned int oopsie_type_count(void);
/* The extension of type `i`, or NULL. */
const char *oopsie_type_ext(unsigned int i);
/* A short description of type `i`, or NULL. */
const char *oopsie_type_desc(unsigned int i);

#ifdef __cplusplus
}
#endif
#endif
