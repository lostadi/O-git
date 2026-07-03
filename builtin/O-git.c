#define USE_THE_REPOSITORY_VARIABLE
#include "builtin.h"
#include "config.h"
#include "gettext.h"
#include "graph-object.h"
#include "hex.h"
#include "object-name.h"
#include "odb.h"
#include "parse-options.h"
#include "quote.h"
#include "refs.h"
#include "repository.h"
#include "strbuf.h"

static const char * const o_git_usage[] = {
	N_("git O-git <snapshot|show|list> [<options>]"),
	NULL
};

static const char * const o_git_snapshot_usage[] = {
	N_("git O-git snapshot [--stdin] [--intent=<text>] [--ref=<ref>] [--no-update-ref]\n"
	   "                      [--parent=<object>] [<object>...]"),
	NULL
};

static const char * const o_git_show_usage[] = {
	N_("git O-git show [--ref=<ref>] [<object>]"),
	NULL
};

static const char * const o_git_list_usage[] = {
	N_("git O-git list [--ref=<ref>]"),
	NULL
};

static const char *default_graph_ref = "refs/graphs/main";

static void add_quoted_kv(struct strbuf *buf, const char *key, const char *value)
{
	strbuf_addf(buf, "%s ", key);
	quote_c_style(value ? value : "", buf, NULL, 0);
	strbuf_addch(buf, '\n');
}

static void add_oid_kv(struct strbuf *buf, const char *key,
		       const struct object_id *oid)
{
	strbuf_addf(buf, "%s %s\n", key, oid_to_hex(oid));
}

static int read_graph_ref(struct repository *repo, const char *refname,
			  struct object_id *oid)
{
	return refs_read_ref(get_main_ref_store(repo), refname, oid);
}

static void enable_graph_object_extension(struct repository *repo)
{
	if (upgrade_repository_format(repo, 1) < 0)
		die(_("unable to upgrade repository format for graph objects"));
	repo_config_set(repo, "extensions.graphobjects", "true");
}

static int cmd_o_git_snapshot(int argc, const char **argv,
			      const char *prefix,
			      struct repository *repo)
{
	const char *intent = NULL;
	const char *refname = default_graph_ref;
	const char *parent_name = NULL;
	int update_ref = 1;
	int from_stdin = 0;
	struct object_id head_oid;
	struct object_id parent_oid;
	struct object_id graph_oid;
	struct strbuf payload = STRBUF_INIT;
	int have_head;
	int have_parent = 0;
	int i;
	struct option options[] = {
		OPT_STRING(0, "intent", &intent, N_("text"),
			   N_("human intent for this graph snapshot")),
		OPT_STRING(0, "ref", &refname, N_("ref"),
			   N_("graph ref to update")),
		OPT_BOOL(0, "update-ref", &update_ref,
			 N_("update the graph ref")),
		OPT_STRING(0, "parent", &parent_name, N_("object"),
			   N_("parent graph object")),
		OPT_BOOL(0, "stdin", &from_stdin,
			 N_("read the complete graph payload from stdin")),
		OPT_END()
	};

	argc = parse_options(argc, argv, prefix, options,
			     o_git_snapshot_usage, 0);

	if (from_stdin) {
		if (argc || intent || parent_name)
			usage_with_options(o_git_snapshot_usage, options);
		if (strbuf_read(&payload, 0, 0) < 0)
			die_errno(_("could not read graph payload from stdin"));
		goto write_payload;
	}

	if (parent_name) {
		if (repo_get_oid(repo, parent_name, &parent_oid))
			die(_("not a valid parent object: %s"), parent_name);
		have_parent = 1;
	} else if (!read_graph_ref(repo, refname, &parent_oid)) {
		have_parent = 1;
	}

	have_head = !repo_get_oid(repo, "HEAD", &head_oid);

	strbuf_addstr(&payload, "graph v1\n");
	strbuf_addstr(&payload, "kind snapshot\n");
	if (have_head)
		add_oid_kv(&payload, "head", &head_oid);
	else
		strbuf_addstr(&payload, "head <unborn>\n");
	if (have_parent)
		add_oid_kv(&payload, "parent", &parent_oid);
	add_quoted_kv(&payload, "intent", intent);

	for (i = 0; i < argc; i++) {
		struct object_id oid;

		if (repo_get_oid(repo, argv[i], &oid))
			die(_("not a valid object: %s"), argv[i]);
		strbuf_addf(&payload, "object %s ", oid_to_hex(&oid));
		quote_c_style(argv[i], &payload, NULL, 0);
		strbuf_addch(&payload, '\n');
	}

write_payload:
	enable_graph_object_extension(repo);
	if (odb_write_object(repo->objects, payload.buf, payload.len,
			     OBJ_GRAPH, &graph_oid) < 0)
		die(_("unable to write graph payload"));

	if (update_ref &&
	    refs_update_ref(get_main_ref_store(repo), "O-git snapshot",
			    refname, &graph_oid, NULL, 0,
			    UPDATE_REFS_DIE_ON_ERR))
		die(_("unable to update %s"), refname);

	strbuf_release(&payload);
	puts(oid_to_hex(&graph_oid));
	return 0;
}

static int cmd_o_git_show(int argc, const char **argv,
			  const char *prefix,
			  struct repository *repo)
{
	const char *refname = default_graph_ref;
	struct object_id graph_oid;
	enum object_type type;
	size_t size;
	void *buf;
	struct option options[] = {
		OPT_STRING(0, "ref", &refname, N_("ref"),
			   N_("graph ref to read when no object is given")),
		OPT_END()
	};

	argc = parse_options(argc, argv, prefix, options,
			     o_git_show_usage, 0);
	if (argc > 1)
		usage_with_options(o_git_show_usage, options);

	if (argc == 1) {
		if (repo_get_oid(repo, argv[0], &graph_oid))
			die(_("not a valid graph object: %s"), argv[0]);
	} else if (read_graph_ref(repo, refname, &graph_oid)) {
		die(_("unable to resolve %s"), refname);
	}

	buf = odb_read_object(repo->objects, &graph_oid, &type, &size);
	if (!buf)
		die(_("unable to read graph object %s"), oid_to_hex(&graph_oid));
	if (type != OBJ_GRAPH &&
	    !(type == OBJ_BLOB && is_o_git_graph_payload(buf, size)))
		die(_("graph object %s is a %s, not a graph"),
		    oid_to_hex(&graph_oid), type_name(type));

	fwrite(buf, 1, size, stdout);
	free(buf);
	return 0;
}

static int cmd_o_git_list(int argc, const char **argv,
			  const char *prefix,
			  struct repository *repo)
{
	const char *refname = default_graph_ref;
	struct object_id graph_oid;
	struct option options[] = {
		OPT_STRING(0, "ref", &refname, N_("ref"),
			   N_("graph ref to read")),
		OPT_END()
	};

	argc = parse_options(argc, argv, prefix, options,
			     o_git_list_usage, 0);
	if (argc)
		usage_with_options(o_git_list_usage, options);
	if (read_graph_ref(repo, refname, &graph_oid))
		die(_("unable to resolve %s"), refname);
	printf("%s %s\n", oid_to_hex(&graph_oid), refname);
	return 0;
}

int cmd_o_git(int argc, const char **argv, const char *prefix,
	      struct repository *repo)
{
	const char *cmd;
	struct option options[] = {
		OPT_END()
	};

	if (argc < 2 || !strcmp(argv[1], "-h") || !strcmp(argv[1], "--help"))
		usage_with_options(o_git_usage, options);

	cmd = argv[1];
	argc--;
	argv++;

	if (!strcmp(cmd, "snapshot"))
		return cmd_o_git_snapshot(argc, argv, prefix, repo);
	if (!strcmp(cmd, "show"))
		return cmd_o_git_show(argc, argv, prefix, repo);
	if (!strcmp(cmd, "list"))
		return cmd_o_git_list(argc, argv, prefix, repo);

	usage_msg_opt(_("unknown O-git subcommand"), o_git_usage, options);
}
