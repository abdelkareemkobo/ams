#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.13"
# dependencies = [
#   "huggingface-hub==2.4.0",
#   "pyarrow==26.0.1",
#   "semble==0.7.1",
#   "model2vec==0.10.0",
#   "numpy==2.5.4",
# ]
# ///
"""Benchmark only pinned public HF datasets; never open a personal session store.

Raw data, generated Pi sessions, indexes and JSON results stay in benchmark-local.
Only aggregate Markdown is publishable. There is deliberately no --db, --cases,
--root or arbitrary dataset input. This evaluates retrieval, not answer generation.
"""
import argparse
from collections import Counter, defaultdict
import csv
from datetime import datetime, timezone
import hashlib
import importlib.metadata
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import statistics
import subprocess
import tempfile
import uuid

from huggingface_hub import hf_hub_download, snapshot_download
import pyarrow.parquet as pq

SOURCES = {
    'locomo': ('bhoy/locomo', '05c7cbec744ae923d22d4d1a5a17dc4a7a7bd0f5', 'data/test-00000-of-00001.parquet'),
    'scifact_corpus': ('BeIR/scifact', 'b3b5335604bf5ee3c4447671af975ea25143d4f5', 'corpus/corpus-00000-of-00001.parquet'),
    'scifact_queries': ('BeIR/scifact', 'b3b5335604bf5ee3c4447671af975ea25143d4f5', 'queries/queries-00000-of-00001.parquet'),
    'scifact_qrels': ('BeIR/scifact-qrels', '2938d17dc3b09882fdb8c12bbbe2e2dc0e75a029', 'test.tsv'),
}
MODEL = ('minishlab/potion-code-16M-v2', 'e9d2a44ca6a05ac6685f3b23709ea57eb7352d5b')
LEXICAL_METHODS = ['exact-phrase', 'keyword-and', 'keyword-coverage', 'bm25-document']
METHODS = LEXICAL_METHODS + ['ams-find', 'ams-semantic', 'ams-hybrid', 'semble-bm25', 'semble-hybrid']
WORDS = re.compile(r'\w+')
# English function/question words only; retain negation, numbers and technical terms.
STOPWORDS = set('a an and are as at be been being by can could did do does for from had has have how i if in into is it its me my of on or our should than that the their them then there these they this those to was we were what when where which who why will with would you your s t'.split())
DIALOG_ID = re.compile(r'D(\d+):(\d+)')


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fetch(name, work, provenance):
    repo, revision, filename = SOURCES[name]
    path = Path(hf_hub_download(repo, filename, repo_type='dataset', revision=revision, cache_dir=work/'hub'))
    provenance[name] = {'repository': repo, 'revision': revision, 'file': filename, 'sha256': sha(path)}
    return path


def parquet_rows(path):
    for batch in pq.ParquetFile(path).iter_batches(batch_size=16):
        yield from batch.to_pylist()


def dialog_key(value):
    match = DIALOG_ID.fullmatch(value)
    if not match:
        raise ValueError(f'Invalid public dialog annotation: {value!r}')
    return tuple(map(int, match.groups()))


def locomo(work, provenance):
    groups = {}; conversations = {}; skipped = Counter(); normalized = 0; rows = 0
    for row in parquet_rows(fetch('locomo', work, provenance)):
        rows += 1
        key = row['conv_id']
        if key not in groups:
            conversation = json.loads(row['conversation'])
            documents = {}; turns = {}
            for session in sorted((k for k,v in conversation.items() if k.startswith('session_') and isinstance(v,list)), key=lambda k:int(k.split('_')[1])):
                date = conversation[session+'_date_time']
                text = [f'Date: {date}']
                for turn in conversation[session]:
                    turns[dialog_key(turn['dia_id'])] = session
                    text.append(f"{turn['speaker']}: {turn['text']}")
                    if turn.get('blip_caption'):
                        text.append('Image caption: '+turn['blip_caption'])
                documents[session] = {'title': f"{conversation['speaker_a']} and {conversation['speaker_b']}, {session}, {date}", 'text': '\n'.join(text)}
            groups[key] = {'documents': documents, 'queries': [], 'turns': turns}
            conversations[key] = row['conversation']
        elif conversations[key] != row['conversation']:
            raise ValueError('Inconsistent public history for one conversation')
        if row['category'] == 5:
            skipped['adversarial'] += 1
            continue
        evidence = json.loads(row['evidence'])
        if not evidence:
            skipped['no_evidence'] += 1
            continue
        gold = {}
        for item in evidence:
            # Upstream annotations sometimes combine IDs or zero-pad turn numbers.
            matches = list(DIALOG_ID.finditer(item))
            if not matches or DIALOG_ID.sub('',item).strip(' ,;'):
                raise ValueError(f'Unsupported public evidence annotation: {item!r}')
            normalized += len(matches)>1 or any(str(int(m[2])) != m[2] for m in matches)
            for match in matches:
                session = groups[key]['turns'][tuple(map(int,match.groups()))]
                gold[session] = 1
        groups[key]['queries'].append({'query': row['question'], 'gold': gold})
    return [groups[k] for k in sorted(groups)], {'source_rows': rows, 'excluded': dict(skipped), 'normalized_evidence_entries': normalized, 'task': 'Evidence-dialog IDs mapped to sessions, scoped to each conversation; text and supplied captions only.'}


def scifact(work, provenance):
    documents = {str(row['_id']): {'title': row['title'], 'text': row['text']} for row in parquet_rows(fetch('scifact_corpus',work,provenance))}
    queries = {str(row['_id']): row['text'] for row in parquet_rows(fetch('scifact_queries',work,provenance))}
    gold = defaultdict(dict)
    with fetch('scifact_qrels',work,provenance).open() as stream:
        for row in csv.DictReader(stream, delimiter='\t'):
            if int(row['score'])>0:
                gold[row['query-id']][row['corpus-id']] = int(row['score'])
    cases = [{'query': queries[key], 'gold': gold[key]} for key in sorted(gold)]
    return [{'documents': documents, 'queries': cases}], {'source_queries': len(queries), 'task': 'Full scientific-paper corpus; only queries with official test qrels.'}


def lexical_index(documents):
    keys = sorted(documents)
    db = sqlite3.connect(':memory:')
    db.execute("CREATE VIRTUAL TABLE documents USING fts5(title, body, tokenize='porter unicode61')")
    texts = {}; terms = {}
    for number,key in enumerate(keys,1):
        document = documents[key]
        text = document['title']+'\n'+document['text']
        texts[key] = ' '.join(text.casefold().split())
        terms[key] = set(WORDS.findall(text.casefold()))
        db.execute('INSERT INTO documents(rowid,title,body) VALUES(?,?,?)',
                   (number,document['title'],document['text']))
    db.commit()
    return db,keys,texts,terms


def lexical_orders(query, index):
    db,keys,texts,terms = index
    phrase = ' '.join(query.casefold().split())
    occurrences = {key:text.count(phrase) for key,text in texts.items()} if phrase else {}
    words = set(WORDS.findall(query.casefold()))-STOPWORDS
    coverage = {key:len(words & present) for key,present in terms.items()}
    expression = ' OR '.join('"'+word+'"' for word in sorted(words))
    bm25 = db.execute(
        'SELECT rowid FROM documents WHERE documents MATCH ? ORDER BY bm25(documents,2.0,1.0),rowid LIMIT 10',
        (expression,)) if expression else []
    return {
        'exact-phrase': sorted((key for key in keys if occurrences.get(key,0)>0),
                               key=lambda key:(-occurrences[key],key))[:10],
        'keyword-and': [key for key in keys if words and words<=terms[key]][:10],
        'keyword-coverage': sorted((key for key in keys if coverage[key]>0),
                                    key=lambda key:(-coverage[key],key))[:10],
        'bm25-document': [keys[row[0]-1] for row in bm25],
    }


def score(order, gold):
    assert gold and all(value>0 for value in gold.values())
    assert len(order)==len(set(order))
    relevant = [rank for rank,key in enumerate(order[:10],1) if key in gold]
    dcg = sum((2**gold[key]-1)/math.log2(rank+1) for rank,key in enumerate(order[:10],1) if key in gold)
    ideal = sum((2**value-1)/math.log2(rank+1) for rank,value in enumerate(sorted(gold.values(),reverse=True)[:10],1))
    return {'mrr_at_10': 1/min(relevant) if relevant else 0, 'ndcg_at_10': dcg/ideal,
            'recall_at_10': len(relevant)/len(gold), 'hit_at_1': float(1 in relevant), 'hit_at_10': float(bool(relevant))}


def bucket(query):
    count = len(query.split())
    return 'short_1_4' if count<=4 else 'medium_5_12' if count<=12 else 'long_13_plus'


def aggregate(rows):
    return {group: {'queries': len(selected), **{key: statistics.mean(row['metrics'][key] for row in selected) for key in selected[0]['metrics']}}
            for group in ['all','short_1_4','medium_5_12','long_13_plus']
            if (selected := [row for row in rows if group=='all' or row['length']==group])}


def command(binary, database, env, *args):
    result = subprocess.run([str(binary), f'--db={database}', '--json', *args], env=env, capture_output=True, text=True, timeout=180)
    if result.returncode:
        raise RuntimeError(result.stderr)
    return json.loads(result.stdout)


def evaluate_group(group, binary, model, workspace):
    from semble import ContentType, SembleIndex
    native = workspace/'sessions'; native.mkdir()
    markdown = workspace/'docs'; markdown.mkdir()
    identities = {}; filenames = {}
    for number,(key,document) in enumerate(sorted(group['documents'].items())):
        identity = str(uuid.uuid5(uuid.NAMESPACE_URL, 'ams-public-benchmark/'+key))
        identities[identity] = key; filenames[f'{number:05}.md'] = key
        rows = [
            {'type':'session','version':3,'id':identity,'timestamp':'2020-01-01T00:00:00Z','cwd':'/public-benchmark'},
            {'type':'message','id':'body','parentId':None,'timestamp':'2020-01-01T00:00:00Z','message':{'role':'user','content':[{'type':'text','text':document['text']}]}},
            {'type':'session_info','id':'title','parentId':'body','timestamp':'2020-01-01T00:00:00Z','name':document['title']},
        ]
        (native/f'{number:05}.jsonl').write_text(''.join(json.dumps(row,ensure_ascii=False)+'\n' for row in rows))
        (markdown/f'{number:05}.md').write_text(f"# {document['title']}\n\n{document['text']}\n")
    database = workspace/'catalog.sqlite3'
    env = dict(os.environ, HOME=str(workspace/'home'), XDG_STATE_HOME=str(workspace/'state'), XDG_CONFIG_HOME=str(workspace/'config'), HF_HUB_OFFLINE='1', RAYON_NUM_THREADS='1')
    scan = command(binary,database,env,'scan','--no-defaults','--root',f'pi={native}')
    if scan['errors'] or scan['scanned']!=len(group['documents']):
        raise RuntimeError('Public source indexing was incomplete')
    command(binary,database,env,'embed','--model',str(model))
    connection = sqlite3.connect(database.as_uri()+'?mode=ro',uri=True)
    lookup = {row[0]: identities[row[1]] for row in connection.execute("SELECT id,native_id FROM entries WHERE status='ok'")}
    connection.close()
    assert len(lookup)==len(group['documents'])
    index = SembleIndex.from_path(markdown,content=ContentType.DOCS,model_path=str(model))
    assert index.stats.indexed_files==len(group['documents'])
    lexical = lexical_index(group['documents'])
    results = {method: [] for method in METHODS}
    for case in group['queries']:
        assert case['query'].strip() and set(case['gold'])<=set(group['documents'])
        for method,order in lexical_orders(case['query'],lexical).items():
            results[method].append({'length':bucket(case['query']),'metrics':score(order,case['gold'])})
        for method,verb,flags in [('ams-find','find',[]),('ams-semantic','ask',['--model',str(model),'--semantic-only']),('ams-hybrid','ask',['--model',str(model)])]:
            hits = command(binary,database,env,verb,case['query'],'-n','10',*flags)
            order = [lookup[hit['id']] for hit in hits]
            results[method].append({'length':bucket(case['query']),'metrics':score(order,case['gold'])})
        for method,alpha in [('semble-bm25',0.0),('semble-hybrid',None)]:
            order = []; seen = set()
            for hit in index.search(case['query'],top_k=len(index.chunks),alpha=alpha,rerank=False,max_snippet_lines=0):
                key = filenames[Path(hit.chunk.file_path).name]
                if key not in seen:
                    order.append(key); seen.add(key)
                if len(order)==10: break
            results[method].append({'length':bucket(case['query']),'metrics':score(order,case['gold'])})
    lexical[0].close()
    return results, len(index.chunks)


def markdown_report(report):
    lines = ['# Public retrieval benchmark', '', 'Generated from pinned public Hugging Face data only. No private sessions or query sets.', '',
             f"Run: {report['run_utc']}. ams binary SHA-256: `{report['ams_sha256']}`.", '',
             f"Model: `{MODEL[0]}` at `{MODEL[1]}`. All inference is local Model2Vec; no generated answers or LLM judge.", '',
             'Ranking quality only: fresh ams CLI calls and warm Semble API calls are not a fair latency comparison.', '',
             '## Environment', '', ', '.join(f'{name} {version}' for name,version in report['versions'].items())+f", SQLite {report['sqlite_version']}", '', '## Dataset provenance', '']
    for source in report['sources'].values():
        lines.append(f"- [{source['repository']}](https://huggingface.co/datasets/{source['repository']}) at `{source['revision']}`; `{source['file']}` SHA-256 `{source['sha256']}`.")
    for name,dataset in report['datasets'].items():
        lines.extend(['', '## '+name, '', f"{dataset['queries']} queries; {dataset['documents']} documents across {dataset['corpora']} corpus/corpora. Candidate documents per query: {dataset['candidate_range'][0]}–{dataset['candidate_range'][1]}.", '', dataset['task'], ''])
        if 'excluded' in dataset:
            lines.append('Excluded source rows: '+', '.join(f'{key}={value}' for key,value in dataset['excluded'].items())+'.')
            lines.append(f"Normalized combined/zero-padded evidence entries: {dataset['normalized_evidence_entries']}.")
        lines.extend(['', '| Method | MRR@10 | nDCG@10 | Recall@10 | Hit@1 | Hit@10 |', '|---|---:|---:|---:|---:|---:|'])
        for method,values in dataset['metrics'].items():
            v = values['all']
            lines.append(f"| {method} | {v['mrr_at_10']:.4f} | {v['ndcg_at_10']:.4f} | {v['recall_at_10']:.4f} | {v['hit_at_1']:.1%} | {v['hit_at_10']:.1%} |")
        lines.extend(['', '### Query-length breakdown (ams hybrid)', '', '| Whitespace words | Queries | MRR@10 | Recall@10 |', '|---|---:|---:|---:|'])
        for key,value in dataset['metrics']['ams-hybrid'].items():
            if key!='all': lines.append(f"| {key} | {value['queries']} | {value['mrr_at_10']:.4f} | {value['recall_at_10']:.4f} |")
    lines.extend([
        '', '## Limits', '',
        'Exact-phrase is a case-folded literal substring after whitespace normalization, ranked by occurrence count. Keyword AND requires all non-stopword tokens; coverage ranks distinct matched query tokens, not repeated hits. Ties use public document IDs. Standalone document BM25 uses SQLite FTS5 porter/unicode61, OR query terms, title/body weights 2:1, and BM25-score/document-ID order. See the methodology for limitations.', '',
        'LoCoMo is evidence-session retrieval on the community HF test split, not official QA accuracy. Supplied image captions are text inputs; answers, evidence annotations, generated summaries and observations are never indexed. SciFact measures claims-to-paper retrieval, not coding-session refinding.', '',
        'Semble uses docs mode with code reranking disabled, its default 512-token encoding policy, and all chunks before session deduplication. Both products retain their own preprocessing/chunking. These are not Semble code-span leaderboard scores.', '',
        'Length buckets are observational, not paired rewrites or a causal test of word count. Very small buckets are not reliable quality estimates; inspect the query counts before comparing them.', '',
        'Raw downloads, generated sessions, indexes and detailed aggregates stay under ignored `benchmark-local/public/`. Only this aggregate report and the public-only runner belong in Git.', '',
    ])
    return '\n'.join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--ams', type=Path, default=Path('target/release/ams'))
    parser.add_argument('--dataset', choices=['all','locomo','scifact'], default='all')
    parser.add_argument('--report', type=Path, default=Path('benchmark-local/public/results.md'))
    args = parser.parse_args()
    os.umask(0o077)
    root = Path(__file__).resolve().parents[1]
    work = root/'benchmark-local/public'; work.mkdir(parents=True,exist_ok=True,mode=0o700)
    os.environ.update(SEMBLE_INDEX_WORKERS='0',SEMBLE_MAX_FILE_BYTES='10000000',SEMBLE_CACHE_LOCATION=str(work/'semble-cache'),RAYON_NUM_THREADS='1')
    if os.environ.get('PYTHONHASHSEED')!='0':
        parser.error('set PYTHONHASHSEED=0 before starting Python for reproducible Semble ties')
    binary = args.ams.resolve()
    model = Path(snapshot_download(MODEL[0],revision=MODEL[1],allow_patterns=['config.json','tokenizer.json','model.safetensors'],cache_dir=work/'hub'))
    report = {'run_utc':datetime.now(timezone.utc).isoformat(),'ams_sha256':sha(binary),'runner_sha256':sha(Path(__file__)),
              'sqlite_version':sqlite3.sqlite_version,
              'versions':{name:importlib.metadata.version(name) for name in ['semble','model2vec','numpy','pyarrow','huggingface-hub']},
              'model':{'repository':MODEL[0],'revision':MODEL[1],'assets':{p.name:sha(p) for p in sorted(model.iterdir()) if p.is_file()}},'sources':{},'datasets':{}}
    loaders = {'locomo':locomo,'scifact':scifact}
    for name in loaders if args.dataset=='all' else [args.dataset]:
        groups,metadata = loaders[name](work,report['sources'])
        collected = {method:[] for method in METHODS}; chunks = 0
        for group in groups:
            with tempfile.TemporaryDirectory(prefix=name+'-',dir=work) as temporary:
                rows,count = evaluate_group(group,binary,model,Path(temporary)); chunks += count
                for method in METHODS: collected[method].extend(rows[method])
        counts = [len(g['documents']) for g in groups]
        report['datasets'][name] = {**metadata,'corpora':len(groups),'documents':sum(counts),'candidate_range':[min(counts),max(counts)],
                                    'queries':sum(len(g['queries']) for g in groups),'semble_chunks':chunks,
                                    'metrics':{method:aggregate(rows) for method,rows in collected.items()}}
        print(json.dumps({'dataset':name,**{method:values['all'] for method,values in report['datasets'][name]['metrics'].items()}},indent=2))
    (work/'results.json').write_text(json.dumps(report,indent=2)+'\n')
    args.report.parent.mkdir(parents=True,exist_ok=True)
    args.report.write_text(markdown_report(report))


if __name__=='__main__':
    main()
