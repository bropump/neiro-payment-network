#!/usr/bin/env node
import fs from 'node:fs';
import path from 'node:path';
import {parseArgs} from 'node:util';
import {fileURLToPath} from 'node:url';
import {GENESIS,rpcClient,termsFromConfig,publish,jsonObject,rpcAccount,safeErrorCode} from './publisher.ts';
import {PROGRAM,MAGIC,recordAddress,readRecord} from '../client/read-record.mjs';
import {loadSigner} from './signer.ts';
import assert from 'node:assert/strict';
import type {Action} from './publisher.ts';
const isAction=(value: string): value is Action=>['check','publish','renew','close'].includes(value);
import {protectFile} from './protect.ts';
export async function main(args: string[]=process.argv.slice(2),env: NodeJS.ProcessEnv=process.env) {
  const {values:v,positionals}=parseArgs({args,allowPositionals:true,options:{
    operator:{type:'string'},url:{type:'string'},config:{type:'string',default:'kora.toml'},
    'signers-config':{type:'string',default:'signers.toml'},'signer-name':{type:'string'},
    'state-dir':{type:'string'},genesis:{type:'string',default:GENESIS},
    'recover-legacy-signature':{type:'string'},'recover-legacy-before-slot':{type:'string'},
    help:{type:'boolean',default:false}
  }});
  if(v.help){console.log('node runner.ts protect|address|discover|check|publish|close --operator PUBKEY --url HTTPS --config kora.toml --signers-config signers.toml --state-dir PRIVATE_DIR\nUse SOLANA_RPC_URL for RPC, Kora signer environment for credentials. Listings publish once (v6) and update only when URL or fee terms change; no 24h renewal daemon is required. Live availability and SOL capacity are checked directly against stock Kora and Solana RPC.');return;}
  if(positionals.length!==1)throw Error('one action required');
  const action=positionals[0];
  if(action==='protect'){assert(v.operator,'operator required');const result=protectFile(v.config,v.operator);console.log(JSON.stringify(result));console.log('Listing address added or already present. Restart every Kora instance using this key before publishing. No transaction sent.');return;}
  if(action==='address'){assert(v.operator,'operator required');console.log(recordAddress(v.operator));return;}
  const rpc=rpcClient(env.SOLANA_RPC_URL||env.RPC_URL||'https://api.mainnet-beta.solana.com');
  if(action==='discover') {
    if(await rpc('getGenesisHash')!==v.genesis)throw Error('wrong network');
    const records=await rpc('getProgramAccounts',[PROGRAM,{commitment:'finalized',encoding:'base64',filters:[{dataSize:733},{memcmp:{offset:33,bytes:Buffer.from(MAGIC).toString('base64'),encoding:'base64'}}]}]);
    if(!Array.isArray(records))throw Error('invalid discovery response');
    let rejected=0;
    for(const candidate of records){try{const r=jsonObject(candidate),account=rpcAccount(r.account);assert(typeof r.pubkey==='string','record address required');
      const terms=readRecord(r.pubkey,account,v.genesis);console.log(JSON.stringify({record:r.pubkey,terms}));
    }catch{rejected++;}}
    console.log(JSON.stringify({scanned:records.length,rejected}));return;
  }
  if(!isAction(action)||!v.operator||!v['state-dir']||(action!=='close'&&!v.url))throw Error('missing or invalid command options');
  let legacyRecovery;
  if(v['recover-legacy-signature']||v['recover-legacy-before-slot']){
    assert((action==='publish'||action==='renew')&&v['recover-legacy-signature']&&v['recover-legacy-before-slot'],'legacy recovery requires publish, signature and cutoff slot');
    const beforeSlot=Number(v['recover-legacy-before-slot']);assert(Number.isSafeInteger(beforeSlot)&&beforeSlot>=0,'invalid legacy cutoff');
    legacyRecovery={signature:v['recover-legacy-signature'],beforeSlot};
  }
  let stage='configuration';
  try {
    let terms;
    if(action!=='close'){
      // Validate the URL before making any request and never follow redirects.
      assert(v.url,'URL required');const u=new URL(v.url);if(u.protocol!=='https:'||u.username||u.password||u.search||u.hash)throw Error('public HTTPS URL required');
      const config=fs.readFileSync(v.config,'utf8'),kora=rpcClient(v.url);stage='live Kora configuration';
      const live=await kora('getConfig',{}),payer=await kora('getPayerSigner',{});
      terms=termsFromConfig(config,v.operator,v.url,v.genesis,live,payer);
    }
    stage='chain validation, signing or reconciliation';
    const result=await publish({rpc,operator:v.operator,genesis:v.genesis,terms,stateDir:path.resolve(v['state-dir']),action,
      legacyRecovery,loadSigner:()=>loadSigner(fs.readFileSync(v['signers-config'],'utf8'),v['signer-name'],env),notify:x=>console.log(JSON.stringify(x))});
    console.log(JSON.stringify(result));
  }catch(error){
    const code=safeErrorCode(error);
    console.error(JSON.stringify({status:'error',stage,code,action:'Preserve state; see docs/RENEWAL.md#when-a-check-fails'}));
    process.exitCode=1;
  }
}
if(process.argv[1]&&path.resolve(process.argv[1])===fileURLToPath(import.meta.url))main().catch(()=>{console.error('Invalid runner configuration. Use --help. No private errors are logged.');process.exitCode=1;});
