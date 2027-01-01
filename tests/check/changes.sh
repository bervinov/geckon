changes_group() {
    mkdir "$WORK/actions" "$WORK/edits" "$WORK/first" "$WORK/twice" "$WORK/many" "$WORK/lines" "$WORK/both"
    same "an edit right after watching begins is not lost" "$(
        node "$TESTS/first.js" edit "$WORK/first" 100 \
            docker run --rm -i --init -v "$TESTS:/t:ro" -v "$WORK/first:/w" node:22-alpine node /t/first.js watch /w |
            tee /dev/stderr | grep -o ^match
    )" match
    same "several edits in a row: the last one is not lost" "$(
        node "$TESTS/twice.js" edit "$WORK/twice" 15 \
            docker run --rm --init -v "$TESTS:/t:ro" -v "$WORK/twice:/w" node:22-alpine node /t/twice.js watch /w |
            tee /dev/stderr | grep -o ^match
    )" match
    same "a container and the Mac both edit a file: each sees everything" "$(
        node "$TESTS/both.js" edit "$WORK/both" 10 \
            docker run --rm -i --init -v "$TESTS:/t:ro" -v "$WORK/both:/w" node:22-alpine node /t/both.js watch /w |
            tee /dev/stderr | grep -o ^match
    )" match
    same "lines in a file that is not closed are seen at once" "$(
        node "$TESTS/lines.js" write "$WORK/lines" 20 \
            docker run --rm --init -v "$TESTS:/t:ro" -v "$WORK/lines:/w" node:22-alpine node /t/lines.js watch /w |
            tee /dev/stderr | grep -o ^match
    )" match
    same "5000 files at once: the program heard about all of them" "$(
        node "$TESTS/many.js" edit "$WORK/many" 5000 \
            docker run --rm --init -v "$TESTS:/t:ro" -v "$WORK/many:/w" node:22-alpine node /t/many.js watch /w |
            tee /dev/stderr | grep -o ^match
    )" match
    same "a Mac folder behaves like Linux" "$(
        docker run --rm --init -v "$TESTS:/t:ro" -v "$WORK/actions:/w" node:22-alpine node /t/files.js /w 15 |
            tee /dev/stderr | grep -o ^match
    )" match
    same "edits on the Mac are seen in a container" \
        "$(python3 "$TESTS/changes.py" "$WORK/edits" 15 | tee /dev/stderr | grep -o ^match)" \
        match

    mkdir -p "$WORK/soon/dist"
    echo >"$WORK/soon/conf"
    docker run -d --init --name soon -v "$TESTS:/t:ro" -v "$WORK/soon:/w" -v "$WORK/soon/conf:/m/conf" \
        -v "$WORK/soon/dist:/m/dist" -p 127.0.0.1:28500:7200 node:22-alpine node /t/soon.js server 2 >/dev/null
    sleep 2
    same "an edit on the Mac is in the very first answer of a port" \
        "$(node "$TESTS/soon.js" client 28500 "$WORK/soon" 8 | tee /dev/stderr | grep -o ^match)" \
        match
}
