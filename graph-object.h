#ifndef GRAPH_OBJECT_H
#define GRAPH_OBJECT_H

#include "object.h"
#include "oid-array.h"

struct graph {
	struct object object;
	struct oid_array refs;
	int malformed;
};

struct graph *lookup_graph(struct repository *r, const struct object_id *oid);
int parse_graph(struct repository *r, struct graph *item);
int parse_graph_buffer(struct repository *r, struct graph *item,
		       const void *data, unsigned long size);
int parse_graph_buffer_lenient(struct repository *r, struct graph *item,
			       const void *data, unsigned long size);
void release_graph_memory(struct graph *graph);
int is_o_git_graph_payload(const void *data, unsigned long size);

#endif
