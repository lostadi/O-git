#include "git-compat-util.h"
#include "alloc.h"
#include "graph-object.h"
#include "hex.h"
#include "odb.h"
#include "repository.h"

struct graph *lookup_graph(struct repository *r, const struct object_id *oid)
{
	struct object *obj = lookup_object(r, oid);

	if (!obj)
		return create_object(r, oid, alloc_graph_node(r));
	return object_as_type(obj, OBJ_GRAPH, 0);
}

void release_graph_memory(struct graph *graph)
{
	oid_array_clear(&graph->refs);
	graph->malformed = 0;
	graph->object.parsed = 0;
}

int is_o_git_graph_payload(const void *data, unsigned long size)
{
	const char *buf = data;

	return (size >= 8 && !memcmp(buf, "graph v1", 8) &&
		(size == 8 || buf[8] == '\n')) ||
	       (size >= 10 && !memcmp(buf, "[snapshot]", 10) &&
		(size == 10 || buf[10] == '\n'));
}

static int parse_full_oid(struct repository *r, const char *buf, size_t len,
			  struct object_id *oid)
{
	size_t hexsz = r->hash_algo->hexsz;

	if (len < hexsz)
		return -1;
	if (get_oid_hex_algop(buf, oid, r->hash_algo))
		return -1;
	if (len > hexsz && !isspace((unsigned char)buf[hexsz]))
		return -1;
	return 0;
}

static int add_line_oid(struct repository *r, struct graph *graph,
			const char *buf, size_t len)
{
	struct object_id oid;

	if (parse_full_oid(r, buf, len, &oid))
		return -1;
	oid_array_append(&graph->refs, &oid);
	return 0;
}

static int parse_line_payload(struct repository *r, struct graph *graph,
			      const char *buf, unsigned long size)
{
	const char *pos = buf;
	const char *end = buf + size;

	while (pos < end) {
		const char *eol = memchr(pos, '\n', end - pos);
		const char *line_end = eol ? eol : end;
		const char *value;
		size_t line_len = line_end - pos;
		size_t value_len;

		if (skip_prefix_mem(pos, line_len, "head ",
				    &value, &value_len)) {
			if (value_len == strlen("<unborn>") &&
			    !memcmp(value, "<unborn>", value_len))
				;
			else if (add_line_oid(r, graph, value, value_len))
				return -1;
		} else if (skip_prefix_mem(pos, line_len, "parent ",
					   &value, &value_len)) {
			if (add_line_oid(r, graph, value, value_len))
				return -1;
		} else if (skip_prefix_mem(pos, line_len, "object ",
					   &value, &value_len)) {
			if (add_line_oid(r, graph, value, value_len))
				return -1;
		}

		if (!eol)
			break;
		pos = eol + 1;
	}

	return 0;
}

static int parse_toml_oid_value(struct repository *r, struct graph *graph,
				const char *value, size_t len)
{
	struct object_id oid;
	size_t hexsz = r->hash_algo->hexsz;

	if (len < hexsz + 1)
		return -1;
	if (get_oid_hex_algop(value, &oid, r->hash_algo))
		return -1;
	if (value[hexsz] != '"')
		return -1;
	oid_array_append(&graph->refs, &oid);
	return 0;
}

static int parse_toml_payload(struct repository *r, struct graph *graph,
			      const char *buf, unsigned long size)
{
	const char *pos = buf;
	const char *end = buf + size;

	while (pos < end) {
		const char *eol = memchr(pos, '\n', end - pos);
		const char *line_end = eol ? eol : end;
		const char *line = pos;
		size_t line_len = line_end - line;
		const char *value;

		while (line_len && isspace((unsigned char)*line)) {
			line++;
			line_len--;
		}

		if (skip_prefix_mem(line, line_len, "git_commit = \"",
				    &value, &line_len)) {
			if (parse_toml_oid_value(r, graph, value, line_len))
				return -1;
		} else if (skip_prefix_mem(line, line_len, "parent_snapshot = \"",
					   &value, &line_len)) {
			if (parse_toml_oid_value(r, graph, value, line_len))
				return -1;
		}

		if (!eol)
			break;
		pos = eol + 1;
	}

	return 0;
}

static int parse_graph_buffer_1(struct repository *r, struct graph *item,
				const void *data, unsigned long size,
				int strict)
{
	const char *buf = data;
	int ret;

	release_graph_memory(item);

	if (memchr(buf, '\0', size)) {
		item->malformed = 1;
		if (!strict)
			goto parsed;
		return -1;
	}
	if (!is_o_git_graph_payload(data, size)) {
		item->malformed = 1;
		if (!strict)
			goto parsed;
		return -1;
	}

	if (size >= 8 && !memcmp(buf, "graph v1", 8))
		ret = parse_line_payload(r, item, buf, size);
	else
		ret = parse_toml_payload(r, item, buf, size);

	if (ret) {
		item->malformed = 1;
		if (!strict)
			goto parsed;
		return ret;
	}
parsed:
	item->object.parsed = 1;
	return 0;
}

int parse_graph_buffer(struct repository *r, struct graph *item,
		       const void *data, unsigned long size)
{
	return parse_graph_buffer_1(r, item, data, size, 1);
}

int parse_graph_buffer_lenient(struct repository *r, struct graph *item,
			       const void *data, unsigned long size)
{
	return parse_graph_buffer_1(r, item, data, size, 0);
}

int parse_graph(struct repository *r, struct graph *item)
{
	enum object_type type;
	size_t size;
	void *data;
	int ret;

	if (item->object.parsed)
		return item->malformed ? -1 : 0;

	data = odb_read_object(r->objects, &item->object.oid, &type, &size);
	if (!data)
		return -1;
	if (type != OBJ_GRAPH) {
		free(data);
		return -1;
	}

	ret = parse_graph_buffer(r, item, data, size);
	free(data);
	return ret;
}
