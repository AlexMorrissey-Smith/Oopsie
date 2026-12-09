/*
 * oopsie_carve.c: drives PhotoRec's carve passes for Oopsie.
 *
 * Copyright (C) 2026 the Oopsie contributors. GPL-3.0-or-later.
 *
 * The scan loop follows QPhotoRec's (qpsearch.cpp and qphbs.cpp, Copyright (C) 1998-2013
 * Christophe GRENIER, GPL-2.0-or-later), with the Qt event pumping replaced by a progress
 * callback. The disk is our own: its reads go to Rust and its writes always fail.
 *
 * PhotoRec reports each finished file through its DFXML hook, xml_log_file_recovered(). Oopsie
 * builds without dfxml.c and defines that hook here, so every carved file reaches Rust with its
 * byte runs while its location list is still intact.
 */
#ifdef HAVE_CONFIG_H
#include <config.h>
#endif

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#ifdef HAVE_UNISTD_H
#include <unistd.h>
#endif

#include "types.h"
#include "common.h"
#include "intrf.h"
#include "dir.h"
#include "fat.h"
#include "fat_dir.h"
#include "list.h"
#include "filegen.h"
#include "photorec.h"
#include "sessionp.h"
#include "log.h"
#include "file_tar.h"
#include "pnext.h"
#include "file_found.h"
#include "psearch.h"
#include "phcfg.h"
#include "dfxml.h"
#ifdef __MINGW32__
/* photorec_check_header.h calls Sleep() on Windows. */
#include <windows.h>
#endif
#include "photorec_check_header.h"

#include "oopsie_carve.h"

#define READ_SIZE (1024 * 512)

extern const arch_fnct_t arch_none;
extern file_enable_t array_file_enable[];

/* One carve per process: PhotoRec keeps global state. */
static const oopsie_carve_cfg *g_cfg = NULL;
static int g_stop = 0;

/* ---------------------------------------------------------------- the read-only disk */

static int oopsie_pread(disk_t *disk, void *buf, const unsigned int count, const uint64_t offset)
{
  (void)disk;
  if (g_cfg == NULL || g_cfg->read == NULL)
    return -1;
  if (offset >= g_cfg->size)
  {
    memset(buf, 0, count);
    return 0;
  }
  {
    const int got = g_cfg->read(g_cfg->ctx, buf, count, offset);
    if (got < 0)
    {
      memset(buf, 0, count);
      return -1;
    }
    if ((unsigned int)got < count)
      memset((char *)buf + got, 0, count - (unsigned int)got);
    return got;
  }
}

static int oopsie_pwrite(disk_t *disk, const void *buf, const unsigned int count, const uint64_t offset)
{
  (void)disk;
  (void)buf;
  (void)count;
  (void)offset;
  return -1; /* Never write to the source (AGENTS.md §2.1). */
}

static int oopsie_sync(disk_t *disk)
{
  (void)disk;
  return 0;
}

static void oopsie_clean(disk_t *disk)
{
  if (disk == NULL)
    return;
  free(disk->device);
  free(disk->model);
  free(disk->serial_no);
  free(disk->fw_rev);
  free(disk);
}

static const char *oopsie_description(disk_t *disk)
{
  snprintf(disk->description_txt, sizeof(disk->description_txt), "Oopsie source - %llu bytes",
           (unsigned long long)disk->disk_size);
  return disk->description_txt;
}

static const char *oopsie_description_short(disk_t *disk)
{
  snprintf(disk->description_short_txt, sizeof(disk->description_short_txt), "Oopsie source");
  return disk->description_short_txt;
}

static disk_t *oopsie_disk_new(uint64_t size, unsigned int sector_size)
{
  disk_t *disk = (disk_t *)calloc(1, sizeof(*disk));
  if (disk == NULL)
    return NULL;
  if (sector_size == 0)
    sector_size = 512;
  disk->device = strdup("oopsie");
  disk->description = oopsie_description;
  disk->description_short = oopsie_description_short;
  disk->pread = oopsie_pread;
  disk->pwrite = oopsie_pwrite;
  disk->sync = oopsie_sync;
  disk->clean = oopsie_clean;
  disk->arch = &arch_none;
  disk->arch_autodetected = &arch_none;
  disk->sector_size = sector_size;
  disk->geom.bytes_per_sector = sector_size;
  disk->geom.heads_per_cylinder = 255;
  disk->geom.sectors_per_head = 63;
  disk->geom.cylinders = (unsigned long)(size / ((uint64_t)sector_size * 255 * 63)) + 1;
  disk->disk_size = size;
  disk->disk_real_size = size;
  disk->access_mode = TESTDISK_O_RDONLY;
  return disk;
}

/* ---------------------------------------------------------------- the DFXML hooks */

void xml_log_file_recovered(const file_recovery_t *file_recovery)
{
  struct td_list_head *tmp;
  unsigned int n = 0;
  unsigned int i = 0;
  oopsie_run *runs;
  const char *ext = "";
  if (g_cfg == NULL || g_cfg->on_file == NULL || file_recovery == NULL ||
      file_recovery->filename[0] == '\0')
    return;
  td_list_for_each(tmp, &file_recovery->location.list)
  {
    const alloc_list_t *element = td_list_entry_const(tmp, const alloc_list_t, list);
    if (element->data > 0)
      n++;
  }
  runs = (oopsie_run *)calloc(n > 0 ? n : 1, sizeof(*runs));
  if (runs == NULL)
    return;
  td_list_for_each(tmp, &file_recovery->location.list)
  {
    const alloc_list_t *element = td_list_entry_const(tmp, const alloc_list_t, list);
    if (element->data > 0 && i < n && element->end >= element->start)
    {
      runs[i].offset = element->start;
      runs[i].len = element->end - element->start + 1;
      i++;
    }
  }
  if (file_recovery->extension != NULL)
    ext = file_recovery->extension;
  else if (file_recovery->file_stat != NULL && file_recovery->file_stat->file_hint != NULL &&
           file_recovery->file_stat->file_hint->extension != NULL)
    ext = file_recovery->file_stat->file_hint->extension;
  g_cfg->on_file(g_cfg->ctx, file_recovery->filename, ext, file_recovery->file_size, runs, i);
  free(runs);
}

void xml_log_file_recovered2(const alloc_data_t *space, const file_recovery_t *file_recovery)
{
  (void)space;
  (void)file_recovery;
}
FILE *xml_open(const char *default_filename, const unsigned int dir_num)
{
  (void)default_filename;
  (void)dir_num;
  return NULL;
}
void xml_close(void) {}
void xml_push(const char *tag, const char *attribute)
{
  (void)tag;
  (void)attribute;
}
void xml_pop(const char *tag) { (void)tag; }
void xml_out2s(const char *tag, const char *value)
{
  (void)tag;
  (void)value;
}
void xml_out2i(const char *tag, const uint64_t value)
{
  (void)tag;
  (void)value;
}
void xml_setup(const disk_t *disk, const partition_t *partition)
{
  (void)disk;
  (void)partition;
}
void xml_set_command_line(const int argc, char **argv)
{
  (void)argc;
  (void)argv;
}
void xml_clear_command_line(void) {}
void xml_add_DFXML_creator(const char *package, const char *version)
{
  (void)package;
  (void)version;
}
void xml_shutdown(void) {}
void xml_printf(const char *__restrict format, ...) { (void)format; }

/* ---------------------------------------------------------------- progress */

static int report(const struct ph_param *params, uint64_t offset)
{
  if (g_stop)
    return 1;
  if (g_cfg->on_progress != NULL &&
      g_cfg->on_progress(g_cfg->ctx, params->pass, offset, g_cfg->size, params->file_nbr) != 0)
    g_stop = 1;
  return g_stop;
}

/* ---------------------------------------------------------------- block size pass */

static pstatus_t oopsie_find_blocksize(struct ph_param *params, alloc_data_t *list_search_space)
{
  uint64_t offset = 0;
  unsigned char *buffer_start;
  unsigned char *buffer_olddata;
  unsigned char *buffer;
  const unsigned int blocksize = params->blocksize;
  const unsigned int read_size = (blocksize > 65536 ? blocksize : 65536);
  const unsigned int buffer_size = blocksize + READ_SIZE;
  alloc_data_t *current_search_space;
  file_recovery_t file_recovery;

  params->file_nbr = 0;
  reset_file_recovery(&file_recovery);
  file_recovery.blocksize = blocksize;
  buffer_start = (unsigned char *)MALLOC(buffer_size);
  buffer_olddata = buffer_start;
  buffer = buffer_olddata + blocksize;
  memset(buffer_olddata, 0, blocksize);
  current_search_space = td_list_entry(list_search_space->list.next, alloc_data_t, list);
  if (current_search_space != list_search_space)
    offset = current_search_space->start;
  params->offset = offset;
  params->disk->pread(params->disk, buffer, READ_SIZE, offset);
  while (current_search_space != list_search_space)
  {
    const uint64_t old_offset = offset;
    {
      file_recovery_t file_recovery_new;
      if (file_recovery.file_stat != NULL && file_recovery.file_stat->file_hint == &file_hint_tar &&
          is_valid_tar_header((const struct tar_posix_header *)(buffer - 0x200)))
      {
        /* Saving a tar: don't look for headers inside it. */
      }
      else
      {
        const struct td_list_head *tmpl;
        file_recovery_new.file_stat = NULL;
        td_list_for_each(tmpl, &file_check_list.list)
        {
          const struct td_list_head *tmp;
          const file_check_list_t *tmp2 = td_list_entry_const(tmpl, const file_check_list_t, list);
          td_list_for_each(tmp, &tmp2->file_checks[buffer[tmp2->offset]].list)
          {
            const file_check_t *file_check = td_list_entry_const(tmp, const file_check_t, list);
            if ((file_check->length == 0 ||
                 memcmp(buffer + file_check->offset, file_check->value, file_check->length) == 0) &&
                file_check->header_check(buffer, read_size, 1, &file_recovery, &file_recovery_new) != 0)
            {
              file_recovery_new.file_stat = file_check->file_stat;
              break;
            }
          }
          if (file_recovery_new.file_stat != NULL)
            break;
        }
        if (file_recovery_new.file_stat != NULL && file_recovery_new.file_stat->file_hint != NULL)
        {
          current_search_space = file_found(current_search_space, offset, file_recovery_new.file_stat);
          params->file_nbr++;
          file_recovery_cpy(&file_recovery, &file_recovery_new);
        }
      }
    }
    if (file_recovery.file_stat != NULL)
    {
      data_check_t res = DC_CONTINUE;
      if (file_recovery.data_check != NULL)
        res = file_recovery.data_check(buffer_olddata, 2 * blocksize, &file_recovery);
      file_recovery.file_size += blocksize;
      if (res == DC_STOP || res == DC_ERROR)
        reset_file_recovery(&file_recovery);
    }
    if (file_recovery.file_stat != NULL && file_recovery.file_stat->file_hint->max_filesize > 0 &&
        file_recovery.file_size >= file_recovery.file_stat->file_hint->max_filesize)
      reset_file_recovery(&file_recovery);

    if (params->file_nbr >= 10)
      current_search_space = list_search_space;
    else
      get_next_sector(list_search_space, &current_search_space, &offset, blocksize);
    if (current_search_space == list_search_space)
      reset_file_recovery(&file_recovery);
    else
      params->offset = offset;
    buffer_olddata += blocksize;
    buffer += blocksize;
    if (old_offset + blocksize != offset || buffer + read_size > buffer_start + buffer_size)
    {
      memcpy(buffer_start, buffer_olddata, blocksize);
      buffer_olddata = buffer_start;
      buffer = buffer_olddata + blocksize;
      params->disk->pread(params->disk, buffer, READ_SIZE, offset);
      if (report(params, offset))
        current_search_space = list_search_space;
    }
  }
  free(buffer_start);
  return g_stop ? PSTATUS_STOP : PSTATUS_OK;
}

/* ---------------------------------------------------------------- carve pass */

static pstatus_t oopsie_carve_pass(struct ph_param *params, const struct ph_options *options,
                                   alloc_data_t *list_search_space)
{
  uint64_t offset;
  unsigned char *buffer_start;
  unsigned char *buffer_olddata;
  unsigned char *buffer;
  pstatus_t ind_stop = PSTATUS_OK;
  const unsigned int blocksize = params->blocksize;
  const unsigned int read_size = (blocksize > 65536 ? blocksize : 65536);
  const unsigned int buffer_size = blocksize + READ_SIZE;
  uint64_t offset_before_back = 0;
  unsigned int back = 0;
  pfstatus_t file_recovered_old = PFSTATUS_BAD;
  alloc_data_t *current_search_space;
  file_recovery_t file_recovery;

  memset(&file_recovery, 0, sizeof(file_recovery));
  reset_file_recovery(&file_recovery);
  file_recovery.blocksize = blocksize;
  buffer_start = (unsigned char *)MALLOC(buffer_size);
  buffer_olddata = buffer_start;
  buffer = buffer_olddata + blocksize;
  memset(buffer_olddata, 0, blocksize);
  current_search_space = td_list_first_entry(&list_search_space->list, alloc_data_t, list);
  offset = set_search_start(params, &current_search_space, list_search_space);
  params->disk->pread(params->disk, buffer, READ_SIZE, offset);
  header_ignored(NULL);
  while (current_search_space != list_search_space)
  {
    pfstatus_t file_recovered = PFSTATUS_BAD;
    const uint64_t old_offset = offset;
    data_check_t data_check_status = DC_SCAN;
    ind_stop = photorec_check_header(&file_recovery, params, options, list_search_space, buffer,
                                     &file_recovered, offset);
    if (file_recovery.file_stat != NULL)
    {
      if ((params->status == STATUS_EXT2_ON || params->status == STATUS_EXT2_ON_SAVE_EVERYTHING) &&
          file_recovery.file_size >= 12 * blocksize && ind_block(buffer, blocksize) != 0)
      {
        file_block_append(&file_recovery, list_search_space, &current_search_space, &offset, blocksize, 0);
        data_check_status = DC_CONTINUE;
        memcpy(buffer, buffer_olddata, blocksize);
      }
      else
      {
        if (file_recovery.handle != NULL)
        {
          if (fwrite(buffer, blocksize, 1, file_recovery.handle) < 1)
          {
            log_critical("Cannot write to file %s after %llu bytes: %s\n", file_recovery.filename,
                         (long long unsigned)file_recovery.file_size, strerror(errno));
            if (errno == EFBIG)
              data_check_status = DC_STOP;
            else
            {
              ind_stop = PSTATUS_ENOSPC;
              params->offset = file_recovery.location.start;
            }
          }
        }
        if (ind_stop == PSTATUS_OK)
        {
          file_block_append(&file_recovery, list_search_space, &current_search_space, &offset, blocksize, 1);
          if (file_recovery.data_check != NULL)
            data_check_status = file_recovery.data_check(buffer_olddata, 2 * blocksize, &file_recovery);
          else
            data_check_status = DC_CONTINUE;
          file_recovery.file_size += blocksize;
        }
      }
      if (data_check_status != DC_STOP && data_check_status != DC_ERROR &&
          file_recovery.file_stat->file_hint->max_filesize > 0 &&
          file_recovery.file_size >= file_recovery.file_stat->file_hint->max_filesize)
        data_check_status = DC_STOP;
      if (data_check_status != DC_STOP && data_check_status != DC_ERROR &&
          file_recovery.file_size + blocksize >= PHOTOREC_MAX_SIZE_32 && is_fat(params->partition))
        data_check_status = DC_STOP;
      if (data_check_status == DC_STOP || data_check_status == DC_ERROR)
      {
        if (data_check_status == DC_ERROR)
          file_recovery.file_size = 0;
        file_recovered = file_finish2(&file_recovery, params, options->paranoid, list_search_space);
      }
    }
    if (ind_stop != PSTATUS_OK)
    {
      file_recovery_aborted(&file_recovery, params, list_search_space);
      free(buffer_start);
      return ind_stop;
    }
    if (file_recovered == PFSTATUS_BAD)
    {
      if (data_check_status == DC_SCAN)
      {
        if (file_recovered_old == PFSTATUS_OK)
        {
          offset_before_back = offset;
          if (back < 5 && get_prev_file_header(list_search_space, &current_search_space, &offset) == 0)
            back++;
          else
          {
            back = 0;
            get_prev_location_smart(list_search_space, &current_search_space, &offset,
                                    file_recovery.location.start);
          }
        }
        else
        {
          get_next_sector(list_search_space, &current_search_space, &offset, blocksize);
          if (offset > offset_before_back)
            back = 0;
        }
      }
    }
    else if (file_recovered == PFSTATUS_OK_TRUNCATED)
    {
      offset_before_back = offset;
      if (back < 5 && get_prev_file_header(list_search_space, &current_search_space, &offset) == 0)
        back++;
      else
      {
        back = 0;
        get_prev_location_smart(list_search_space, &current_search_space, &offset,
                                file_recovery.location.start);
      }
    }
    if (current_search_space == list_search_space)
    {
      file_recovered = file_finish2(&file_recovery, params, options->paranoid, list_search_space);
      if (file_recovered != PFSTATUS_BAD)
        get_prev_location_smart(list_search_space, &current_search_space, &offset,
                                file_recovery.location.start);
    }
    buffer_olddata += blocksize;
    buffer += blocksize;
    if (file_recovered != PFSTATUS_BAD || old_offset + blocksize != offset ||
        buffer + read_size > buffer_start + buffer_size)
    {
      if (file_recovered != PFSTATUS_BAD)
        memset(buffer_start, 0, blocksize);
      else
        memcpy(buffer_start, buffer_olddata, blocksize);
      buffer_olddata = buffer_start;
      buffer = buffer_olddata + blocksize;
      params->disk->pread(params->disk, buffer, READ_SIZE, offset);
      if (ind_stop == PSTATUS_OK)
      {
        params->offset = offset;
        if (report(params, offset))
        {
          file_recovery_aborted(&file_recovery, params, list_search_space);
          free(buffer_start);
          return PSTATUS_STOP;
        }
      }
    }
    file_recovered_old = file_recovered;
  }
  free(buffer_start);
  return ind_stop;
}

/* ---------------------------------------------------------------- file types */

static void apply_only_types(const char *only)
{
  file_enable_t *file_enable;
  if (only == NULL)
  {
    reset_array_file_enable(array_file_enable);
    return;
  }
  for (file_enable = array_file_enable; file_enable->file_hint != NULL; file_enable++)
  {
    const char *ext = file_enable->file_hint->extension;
    const char *p = only;
    file_enable->enable = 0;
    if (ext == NULL)
      continue;
    while (*p != '\0')
    {
      const char *end = strchr(p, ',');
      const size_t len = (end != NULL ? (size_t)(end - p) : strlen(p));
      if (len == strlen(ext) && strncmp(p, ext, len) == 0)
      {
        file_enable->enable = 1;
        break;
      }
      if (end == NULL)
        break;
      p = end + 1;
    }
  }
}

unsigned int oopsie_type_count(void)
{
  unsigned int n = 0;
  while (array_file_enable[n].file_hint != NULL)
    n++;
  return n;
}

const char *oopsie_type_ext(unsigned int i)
{
  if (i >= oopsie_type_count())
    return NULL;
  return array_file_enable[i].file_hint->extension;
}

const char *oopsie_type_desc(unsigned int i)
{
  if (i >= oopsie_type_count())
    return NULL;
  return array_file_enable[i].file_hint->description;
}

/* ---------------------------------------------------------------- entry */

int oopsie_carve(const oopsie_carve_cfg *cfg)
{
  struct ph_param params;
  struct ph_options options;
  alloc_data_t list_search_space;
  disk_t *disk;
  partition_t *partition;
  pstatus_t ind_stop = PSTATUS_OK;
  int result = 0;

  if (cfg == NULL || cfg->read == NULL || cfg->stage_dir == NULL || cfg->size == 0)
    return -1;
  if (g_cfg != NULL)
    return -2; /* one carve per process */
  g_cfg = cfg;
  g_stop = 0;

  disk = oopsie_disk_new(cfg->size, cfg->sector_size);
  if (disk == NULL)
  {
    g_cfg = NULL;
    return -3;
  }
  partition = new_whole_disk(disk);
  if (partition == NULL)
  {
    disk->clean(disk);
    g_cfg = NULL;
    return -3;
  }

  memset(&params, 0, sizeof(params));
  memset(&options, 0, sizeof(options));
  options.paranoid = 1;
  options.keep_corrupted_file = cfg->keep_corrupted ? 1 : 0;
  options.mode_ext2 = 0;
  options.expert = 0;
  options.lowmem = 0;
  options.verbose = 0;
  options.list_file_format = array_file_enable;
  apply_only_types(cfg->only_types);

  params.recup_dir = strdup(cfg->stage_dir);
  params.carve_free_space_only = 0;
  params.disk = disk;
  params.partition = partition;
  params.blocksize = 0;

  TD_INIT_LIST_HEAD(&list_search_space.list);
  init_search_space(&list_search_space, disk, partition);

  params_reset(&params, &options);
  params.dir_num = photorec_mkdir(params.recup_dir, params.dir_num);
  for (params.pass = 0; params.status != STATUS_QUIT; params.pass++)
  {
    switch (params.status)
    {
      case STATUS_UNFORMAT:
      case STATUS_EXT2_ON_BF:
      case STATUS_EXT2_OFF_BF:
        break;
      case STATUS_FIND_OFFSET:
      {
        uint64_t start_offset = 0;
        ind_stop = oopsie_find_blocksize(&params, &list_search_space);
        params.blocksize = find_blocksize(&list_search_space, disk->sector_size, &start_offset);
        update_blocksize(params.blocksize, &list_search_space, start_offset);
        break;
      }
      default:
        ind_stop = oopsie_carve_pass(&params, &options, &list_search_space);
        break;
    }
    switch (ind_stop)
    {
      case PSTATUS_OK:
        status_inc(&params, &options);
        break;
      case PSTATUS_STOP:
        params.status = STATUS_QUIT;
        result = 1;
        break;
      case PSTATUS_EACCES:
      case PSTATUS_ENOSPC:
      default:
        params.status = STATUS_QUIT;
        result = -4;
        break;
    }
    update_stats(params.file_stats, &list_search_space);
  }
  free_search_space(&list_search_space);
  free_header_check();
  free(params.file_stats);
  free(params.recup_dir);
  free(partition);
  disk->clean(disk);
  g_cfg = NULL;
  return result;
}
