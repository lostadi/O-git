#!/bin/sh

test_description='git O-git graph payload plumbing'

. ./test-lib.sh

test_expect_success 'snapshot writes graph object and updates graph ref' '
	test_commit base &&
	file_oid=$(git hash-object base.t) &&
	graph=$(git O-git snapshot --intent "first graph" HEAD "$file_oid") &&

	echo "$graph refs/graphs/main" >expect &&
	git O-git list >actual &&
	test_cmp expect actual &&

	echo 1 >expect &&
	git config --get core.repositoryformatversion >actual &&
	test_cmp expect actual &&
	echo true >expect &&
	git config --type=bool --get extensions.graphobjects >actual &&
	test_cmp expect actual &&

	echo graph >expect &&
	git cat-file -t "$graph" >actual &&
	test_cmp expect actual &&

	git O-git show >payload &&
	grep "^graph v1$" payload &&
	grep "^kind snapshot$" payload &&
	grep "^intent first graph$" payload &&
	grep "^object .* HEAD$" payload
'

test_expect_success 'snapshot chains from previous graph ref' '
	old=$(git rev-parse refs/graphs/main) &&
	new=$(git O-git snapshot --intent second) &&

	test "$old" != "$new" &&
	git O-git show "$new" >payload &&
	grep "^parent $old$" payload
'

test_expect_success 'snapshot --stdin stores exact payload' '
	cat >payload <<-\EOF &&
	graph v1
	kind external
	intent from-stdin
	EOF
	graph=$(git O-git snapshot --stdin <payload) &&
	git O-git show "$graph" >actual &&
	test_cmp payload actual
'

test_expect_success 'legacy blob graph payloads can still be shown' '
	cat >legacy <<-\EOF &&
	graph v1
	kind legacy
	EOF
	legacy=$(git hash-object -w --stdin <legacy) &&
	echo blob >expect &&
	git cat-file -t "$legacy" >actual &&
	test_cmp expect actual &&
	git O-git show "$legacy" >actual &&
	test_cmp legacy actual
'

test_expect_success 'hash-object accepts native graph objects' '
	head_oid=$(git rev-parse HEAD) &&
	cat >manual <<-EOF &&
	graph v1
	kind manual
	head $head_oid
	EOF
	manual=$(git hash-object -t graph -w --stdin <manual) &&
	echo graph >expect &&
	git cat-file -t "$manual" >actual &&
	test_cmp expect actual &&
	git cat-file -p "$manual" >actual &&
	test_cmp manual actual
'

test_expect_success 'snapshot --stdin --no-update-ref leaves graph ref untouched' '
	old=$(git rev-parse refs/graphs/main) &&
	cat >payload <<-\EOF &&
	graph v1
	kind detached
	EOF
	graph=$(git O-git snapshot --stdin --no-update-ref <payload) &&

	test "$graph" != "$old" &&
	echo "$old refs/graphs/main" >expect &&
	git O-git list >actual &&
	test_cmp expect actual &&
	git O-git show "$graph" >actual &&
	test_cmp payload actual
'

test_expect_success 'custom graph refs are independent' '
	custom=$(git O-git snapshot --ref refs/graphs/alt --intent alt HEAD) &&
	main=$(git rev-parse refs/graphs/main) &&

	test "$custom" != "$main" &&
	echo "$custom refs/graphs/alt" >expect &&
	git O-git list --ref refs/graphs/alt >actual &&
	test_cmp expect actual &&
	echo "$main refs/graphs/main" >expect &&
	git O-git list >actual &&
	test_cmp expect actual
'

test_expect_success 'show rejects non-graph object types' '
	test_must_fail git O-git show HEAD 2>err &&
	grep "not a graph" err
'

test_expect_success 'repack fsck and gc preserve graph chains' '
	parent=$(git rev-parse refs/graphs/main) &&
	tip=$(git O-git snapshot --intent packed-chain) &&

	git repack -ad &&
	git fsck --strict &&
	git gc --prune=now &&

	echo graph >expect &&
	git cat-file -t "$tip" >actual &&
	test_cmp expect actual &&
	git cat-file -t "$parent" >actual &&
	test_cmp expect actual &&
	git O-git show "$tip" >payload &&
	grep "^parent $parent$" payload
'

test_expect_success 'rev-list can filter graph objects' '
	main=$(git rev-parse refs/graphs/main) &&
	alt=$(git rev-parse refs/graphs/alt) &&
	git rev-list --objects --all --filter=object:type=graph >actual &&
	grep "^$main" actual &&
	grep "^$alt" actual
'

test_expect_success 'fsck rejects malformed graph ref lines' '
	bad=$(printf "graph v1\nparent nope\n" |
		git hash-object -t graph -w --literally --stdin) &&
	mkdir -p .git/refs/graphs &&
	echo "$bad" >.git/refs/graphs/bad &&
	test_must_fail git fsck --strict >out 2>err &&
	grep "invalid graph payload" err
'

test_expect_success 'snapshot --stdin rejects mixed construction options' '
	cat >payload <<-\EOF &&
	graph v1
	kind invalid
	EOF
	test_must_fail git O-git snapshot --stdin --intent invalid <payload 2>err &&
	grep "usage: git O-git snapshot" err &&
	test_must_fail git O-git snapshot --stdin HEAD <payload 2>err &&
	grep "usage: git O-git snapshot" err
'

test_done
