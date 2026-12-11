// Only secret-free overview/endpoints reads; never fetch application/config/env.
import {readFileSync} from 'node:fs';
import {isDeepStrictEqual} from 'node:util';
import {fileURLToPath} from 'node:url';
import {resolve} from 'node:path';
import {execFileSync} from 'node:child_process';

function changedFields(a,b,path=''){
  if(isDeepStrictEqual(a,b))return [];
  if(a&&b&&typeof a==='object'&&typeof b==='object'&&!Array.isArray(a)&&!Array.isArray(b))
    return [...new Set([...Object.keys(a),...Object.keys(b)])].flatMap(k=>changedFields(a[k],b[k],path?path+'.'+k:k));
  return [path];
}

function officialImageTag(digest){
  // Public registry metadata only, never platform/container configuration.
  const reference='ghcr.io/solana-foundation/kora@'+digest;
  const manifest=JSON.parse(execFileSync('docker',['buildx','imagetools','inspect','--raw',reference],{encoding:'utf8',timeout:120000}));
  const platform=manifest.manifests?.find(m=>m.platform?.os==='linux'&&m.platform.architecture==='amd64');
  if(manifest.manifests && !platform)throw Error('Prior image lacks linux/amd64');
  const metadata=JSON.parse(execFileSync('docker',['buildx','imagetools','inspect','--format','{{json .Image}}',
    platform ? 'ghcr.io/solana-foundation/kora@'+platform.digest : reference],{encoding:'utf8',timeout:120000}));
  const labels=metadata.config?.Labels??{},revision=labels['org.opencontainers.image.revision'];
  if(labels['org.opencontainers.image.source']!=='https://github.com/solana-foundation/kora'||!/^[a-f0-9]{40}$/.test(revision??''))throw Error('Previous image provenance unavailable; no rollout attempted');
  const version=labels['org.opencontainers.image.version'];
  return /^v[0-9]+\.[0-9]+\.[0-9]+$/.test(version) ? version : revision.slice(0,7);
}


export async function updateBunny({app,key,name='stock-kora',lock,enableMetadata=false,setRateLimit=false,fetchFn=fetch,pause=ms=>new Promise(r=>setTimeout(r,ms)),now=Date.now,timeout=300000,resolveImageTag=officialImageTag}) {
  if(!app || !key)throw Error('Missing Bunny deployment credential/reference');
  if(!(lock.channel==='main'||(lock.channel==='stable'&&lock.tag==='v'+lock.version&&lock.image_tag===lock.tag))||!/^ghcr\.io\/solana-foundation\/kora@sha256:[a-f0-9]{64}$/.test(lock.image)||!/^sha256:[a-f0-9]{64}$/.test(lock.runtime_image_digest)||!/^[a-f0-9]{40}$/.test(lock.upstream_commit))throw Error('Invalid verified main image pin');
  const apiBase=`https://api.bunny.net/mc/apps/${encodeURIComponent(app)}`;
  async function read(path){
    if(!['/overview','/endpoints'].includes(path))throw Error('Forbidden platform configuration read');
    const r=await fetchFn(apiBase+path,{headers:{AccessKey:key},redirect:'error',signal:AbortSignal.timeout(30000)});
    if(!r.ok)throw Error(`Bunny overview HTTP ${r.status}`);return r.json();
  }
  async function patch(id,body){
    const r=await fetchFn(apiBase+`/containers/${encodeURIComponent(id)}`,{method:'PATCH',headers:{AccessKey:key,'Content-Type':'application/json'},body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(30000)});
    // PATCH may return a full template including environment. Do not consume it.
    await r.body?.cancel();
    if(!r.ok)throw Error(`Bunny update HTTP ${r.status}`);
  }
  const endpoints=(await read('/endpoints')).items.filter(e=>e.containerName===name&&e.type==='cdn');
  if(endpoints.length!==1)throw Error('Expected one named public Kora endpoint');
  const ep=endpoints[0],url=`https://${ep.publicHost.split(':')[0]}`;
  async function publicState(){
    const out={};
    for(const method of ['getConfig','getPayerSigner']){
      const r=await fetchFn(url,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({jsonrpc:'2.0',id:1,method,params:{}}),redirect:'error',signal:AbortSignal.timeout(15000)});
      const j=await r.json();if(!r.ok||!j.result)throw Error('Public Kora readiness failed');out[method]=j.result;
    }
    return out;
  }
  const containers=s=>s.regions.flatMap(r=>r.pods??[]).flatMap(p=>p.containers??[]).filter(c=>c.name===name);
  const initial=await read('/overview'),running=containers(initial);
  const originalRegions=initial.regions.filter(r=>(r.pods??[]).some(p=>(p.containers??[]).some(c=>c.name===name))).map(r=>r.region);
  const previous=[...new Set(running.map(c=>c.image?.match(/@sha256:[a-f0-9]{64}$/)?.[0].slice(1)))];
  if(!running.length||previous.length!==1||!previous[0])throw Error('Cannot determine one previous image for rollback');
  const before=await publicState(),expected=structuredClone(before);
  // d5a7 adds this public field with the upstream default; no prior setting is overridden.
  if(!Object.hasOwn(expected.getConfig.validation_config,'allowed_transaction_versions'))
    expected.getConfig.validation_config.allowed_transaction_versions=['legacy',0,1];
  // New upstream default denies sponsor-funded Token-2022 reallocation.
  const tokenPolicy=expected.getConfig.validation_config.fee_payer_policy?.token_2022;
  if(tokenPolicy && !Object.hasOwn(tokenPolicy,'allow_reallocate'))tokenPolicy.allow_reallocate=false;
  // Reviewed v3.0.0 transition. Keep the actual baseline intact for rollback.
  // cross_cluster_endpoints remains a local config setting, omitted from the RPC response.
  if (lock.upstream_commit === '22648976aa14f8b1284f5fd427d9e17857ae234f') {
    delete expected.getConfig.validation_config.cross_cluster_endpoints;
    if (tokenPolicy) {
      for (const field of ['allow_initialize_interface_extension', 'allow_withdraw_withheld_tokens']) {
        if (!Object.hasOwn(tokenPolicy, field)) tokenPolicy[field] = false;
      }
    }
  }
  if (lock.upstream_commit === '4f6d706a0073530c9058ca1512120768965eb812') {
    expected.getConfig.validation_config.sponsor_only_programs ??= [];
  }
  const needsMetadata=enableMetadata&&!before.getConfig.validation_config.token_2022.allow_token_metadata_instructions;
  const next={imageTag:lock.image_tag,imageDigest:lock.image.split('@')[1]};
  const rollback={imageDigest:previous[0]};
  console.log(JSON.stringify({stage:'baseline',previousRuntimeDigest:previous[0],targetIndexDigest:lock.image.split('@')[1],targetPlatformDigest:lock.runtime_image_digest}));
  if(needsMetadata){
    if(before.getConfig.enabled_methods.sign_transaction!==true)throw Error('Operator does not match the recorded startup lineage');
    next.entryPoint={commandArray:['/bin/sh','-c'],argumentsArray:[readFileSync(new URL('./bunny-metadata-entrypoint.sh',import.meta.url),'utf8')]};
    rollback.entryPoint=JSON.parse(readFileSync(new URL('./bunny-previous-entrypoint.json',import.meta.url),'utf8'));
    expected.getConfig.validation_config.token_2022.allow_token_metadata_instructions=true;
  }
  if(setRateLimit){
    if(before.getConfig.enabled_methods.sign_transaction!==true || before.getConfig.validation_config.token_2022.allow_token_metadata_instructions!==true)
      throw Error('Rate-limit rollout requires the established metadata-enabled startup lineage');
    next.entryPoint={commandArray:['/bin/sh','-c'],argumentsArray:[readFileSync(new URL('./bunny-rate-limit-entrypoint.sh',import.meta.url),'utf8')]};
    rollback.entryPoint={commandArray:['/bin/sh','-c'],argumentsArray:[readFileSync(new URL('./bunny-metadata-entrypoint.sh',import.meta.url),'utf8')]};
  }
  if([lock.runtime_image_digest,lock.image.split('@')[1]].includes(previous[0])&&!needsMetadata&&!setRateLimit)return {status:'current',commit:lock.upstream_commit,payer:before.getConfig.fee_payers};
  rollback.imageTag=await resolveImageTag(previous[0]);
  async function waitFor(digests,expectedState,transientState){
    const accepted=Array.isArray(digests)?digests:[digests];
    const deadline=now()+timeout;
    while(now()<deadline){
      await pause(5000);const overview=await read('/overview'),active=containers(overview);
      const regionsReady=originalRegions.every(region=>overview.regions.some(r=>r.region===region&&r.status==='active'&&(r.pods??[]).some(p=>(p.containers??[]).some(c=>c.name===name&&c.status==='ready'))));
      if(!regionsReady||active.length<running.length||!active.every(c=>c.status==='ready'&&accepted.some(digest=>c.image?.endsWith('@'+digest))))continue;
      let after;try{after=await publicState();}catch{continue;}
      if(!isDeepStrictEqual(after,expectedState)){
        if(isDeepStrictEqual(after,transientState))continue; // Known pre-transition state can lag a ready overview.
        console.log(JSON.stringify({stage:'unexpected-public-fields',fields:changedFields(expectedState,after)}));
        throw Error('Public payer/settings changed beyond the reviewed upstream defaults');
      }
      return {overview,after};
    }
    throw Error('Rollout readiness timed out');
  }
  try{
    await patch(ep.containerId,next);
    const {overview,after}=await waitFor([lock.runtime_image_digest,lock.image.split('@')[1]],expected,before);
    return {status:'updated',commit:lock.upstream_commit,image:lock.image,previousRuntimeDigest:previous[0],payer:after.getConfig.fee_payers,price:after.getConfig.validation_config.price,metadata:after.getConfig.validation_config.token_2022.allow_token_metadata_instructions,...(setRateLimit?{globalRateLimit:10,perConnectionRateLimit:10,rateLimitScope:'per-process'}:{}),regions:overview.regions.map(r=>({region:r.region,status:r.status,instances:r.instances}))};
  }catch(error){
    console.log(JSON.stringify({stage:'rollback',previousRuntimeDigest:previous[0],reason:error.message}));
    await patch(ep.containerId,rollback);
    try{await waitFor(previous[0],before,expected);}catch{throw Error('Rollout failed; rollback requested but health not confirmed');}
    throw Error('Rollout failed; previous image and public settings verified restored');
  }
}

if(process.argv[1]&&resolve(process.argv[1])===fileURLToPath(import.meta.url)){
  const args=process.argv.slice(2);
  if(args.some(a=>!['--enable-metadata','--set-rate-limit-10'].includes(a)))throw Error('Usage: update-bunny-kora.mjs [--enable-metadata] [--set-rate-limit-10]');
  const lock=JSON.parse(readFileSync(new URL('../examples/operator/kora-release.json',import.meta.url),'utf8'));
  updateBunny({app:process.env.BUNNY_KORA_APP_ID,key:process.env.BUNNY_KORA_API_KEY,name:process.env.BUNNY_KORA_CONTAINER_NAME||'stock-kora',lock,enableMetadata:args.includes('--enable-metadata'),setRateLimit:args.includes('--set-rate-limit-10')})
    .then(result=>console.log(JSON.stringify(result))).catch(error=>{console.error(error.message);process.exitCode=1;});
}
