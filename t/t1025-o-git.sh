#!/bin/sh

test_description='git O-git graph payload plumbing'

. ./test-lib.sh

test_expect_success 'snapshot writes graph blob and updates graph ref' '
	test_commit base &&
	file_oid=$(git hash-object base.t) &&
	graph=$(git O-git snapshot --intent "first graph" HEAD "$file_oid") &&

	echo "$graph refs/graphs/main" >expect &&
	git O-git list >actual &&
	test_cmp expect actual &&

	echo blob >expect &&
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

test_expect_success 'show rejects non-graph blob object types' '
	test_must_fail git O-git show HEAD 2>err &&
	grep "not a blob" err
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
