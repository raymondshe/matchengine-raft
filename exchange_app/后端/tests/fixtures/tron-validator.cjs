// Companion to run_tron_withdrawals.py. All keys are freshly generated in its private temp directory.
const fs = require('node:fs')
const path = require('node:path')
const crypto = require('node:crypto')
const { TronWeb } = require(require.resolve('tronweb', { paths: [process.env.TRON_TEST_MODULES] }))
const { Wallet } = require(require.resolve('ethers', { paths: [process.env.TRON_TEST_MODULES] }))
const [dir, action, value, units] = process.argv.slice(2)
const meta = JSON.parse(fs.readFileSync(path.join(dir, 'node.json')))
const full = 'http://127.0.0.1:' + meta.http, solid = 'http://127.0.0.1:' + meta.solid
const write = (file, data) => fs.writeFileSync(path.join(dir, file), data, { mode: 0o600 })
async function post(origin, method, params) {
  return (await fetch(origin + '/' + method, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(params)
  })).json()
}
async function confirmed(id) {
  for (let n = 0; n < 100; n++) {
    const info = await post(solid, 'walletsolidity/gettransactioninfobyid', { value: id })
    if (info.id) {
      if (info.receipt?.result !== 'SUCCESS') throw Error('Test contract result ' + info.receipt?.result)
      return info
    }
    await new Promise(r => setTimeout(r, 500))
  }
  throw Error('Test node did not solidify the transaction')
}
function configure() {
  const accounts = {}
  for (const name of ['witness', 'issuer', 'payout', 'recipient']) {
    const key = Wallet.createRandom().privateKey.slice(2)
    accounts[name] = { key, base: TronWeb.address.fromPrivateKey(key) }
  }
  let config = fs.readFileSync(process.env.JAVA_TRON_PRIVATE_CONFIG, 'utf8')
  const replace = (old, next) => {
    if (!config.includes(old)) throw Error('Expected the java-tron private-network example config')
    config = config.replaceAll(old, String(next))
  }
  for (const [old, next] of [
    ['16667',meta.http],['16668',meta.solid],['50051',meta.fullgrpc],['50061',meta.grpc],
    ['16666',meta.p2p],['port = 10001','port = '+meta.backup],['minEffectiveConnection = 1','minEffectiveConnection = 0'],
    ['supportConstant = false','supportConstant = true'],['TPL66VK2gCXNCD7EJg9pgJRfqcRazjhUZY',accounts.witness.base],
    ['TVdyt1s88BdiCjKt6K2YuoSmpWScZYK1QF',accounts.witness.base],['TCNVmGtkfknHpKSZXepZDXRowHF7kosxcv',accounts.payout.base],
    ['TAbzgkG8p3yF5aywKVgq9AaAu6hvF2JrVC',accounts.issuer.base],['TMmmvwvkBPBv3Gkw9cGKbZ8PLznYkTu3ep',accounts.recipient.base]
  ]) replace(old, next)
  const witness = /(localwitness = \[\s*)[0-9a-f]{64}/
  if (!witness.test(config)) throw Error('Missing private validator section')
  config = config.replace(witness, (_, prefix) => prefix + accounts.witness.key)
  config += '\nnode.rpc.minEffectiveConnection=0\nnode.discovery.enable=false\nnode.active=[]\nnode.passive=[]\nnode.jsonrpc.httpFullNodeEnable=true\nnode.jsonrpc.httpFullNodePort='+meta.jsonport+'\nnode.rpc.thread=4\nnode.solidity.threads=2\ncommittee.allowTvmConstantinople=1\ncommittee.allowTvmSolidity059=1\ncommittee.allowTvmIstanbul=1\ncommittee.allowTvmLondon=1\nstorage.db.engine="ROCKSDB"\n'
  config += '\nnode.http.PBFTEnable=false\nnode.rpc.PBFTEnable=false\nnode.jsonrpc.httpSolidityEnable=false\nnode.fastForward=[]\nseed.node.ip.list=[]\n'
  write('private.conf', config)
  write('accounts.json', JSON.stringify(accounts))
}
async function main() {
  if (action === 'configure') return configure()
  const accounts = JSON.parse(fs.readFileSync(path.join(dir,'accounts.json')))
  const client = new TronWeb({fullNode:full, solidityNode:solid, eventServer:full, privateKey:accounts.issuer.key})
  const fixture = require('./withdrawal-local-token.json').tvm
  if (action === 'setup') {
    const tx = await client.transactionBuilder.createSmartContract({
      abi: fixture.abi, bytecode: fixture.creation, feeLimit: 500000000, name: 'LocalFixtureUSDT'
    }, accounts.issuer.base)
    const sent = await client.trx.sendRawTransaction(await client.trx.sign(tx))
    if (!sent.result) throw Error('Test contract deployment failed')
    const contract = TronWeb.address.fromHex((await confirmed(tx.txID)).contract_address)
    const token = await client.contract(fixture.abi, contract)
    await confirmed(await token.mint(accounts.issuer.base,'1000000000000').send())
    await confirmed(await token.mint(accounts.payout.base,'75000000').send())
    const password = crypto.randomBytes(24).toString('hex')
    write('wallet-v3.json', await new Wallet('0x'+accounts.payout.key).encrypt(password))
    write('wallet-pass',password)
    const genesis = (await post(full,'wallet/getblockbynum',{num:0})).blockID
    write('token-lab.json',JSON.stringify({genesis,contract,source:accounts.payout.base,to:accounts.recipient.base}))
    return
  }
  const lab = JSON.parse(fs.readFileSync(path.join(dir,'token-lab.json')))
  const token = await client.contract(fixture.abi, lab.contract)
  if (action === 'balance') console.log(String(await token.balanceOf(value).call()))
  else if (action === 'mint' || action === 'transfer') {
    const id = await token[action](value, units).send({feeLimit:300000000})
    await confirmed(id)
    console.log(id)
  } else if (action === 'broadcast') {
    const r = await post(full, 'wallet/broadcasthex', {transaction: fs.readFileSync(value, 'utf8').trim()})
    if (!r.result) throw Error('Local broadcast declined ' + r.code)
    console.log(r.txid)
  } else throw Error('Unknown test action')
}
main().catch(e => { console.error(String(e.message || e).slice(0, 260)); process.exitCode=1 })
