"""Drive the real chat component only inside the throw-away iOS simulator project."""


def install(project):
    # Replace only the album selection and finger actions, not the canvas, file
    # decoding, redaction export, device signing or receipt verification.
    ui = project / "components/platform/SupportPhotos.vue"
    source = ui.read_text()
    end = "defineExpose({ choose, show, close, restore })"
    assert source.count(end) == 1
    source = source.replace(
        end,
        end
        + """
uni.$once('qa-photo-file',async path=>{
  file.value=path
  preview.value=path
  await edit()
  if(!editing.value)uni.$emit('qa-photo-result',{error:issue.value||'未打开遮挡工具'})
})
watch(edited,async yes=>{
  if(!yes)return
  const bytes=file.value
  if(!bytes?.byteLength)return uni.$emit('qa-photo-result',{error:'导出空图片'})
  uni.$emit('qa-mask-hash',bytes)
  await commit(false)
  uni.$emit('qa-photo-result',{error:issue.value||pending.value||''})
})
uni.$emit('qa-photo-ready',ticket)
""",
    )
    ui.write_text(source)
    editor = project / "components/platform/ChatPhotoMask.vue"
    source = editor.read_text()
    location = "state.drop=maskEditor(host,packet.src,emit,()=>emit(''))"
    assert source.count(location) == 1
    source = source.replace(
        location,
        location
        + """
    const mark=()=>{
      const cv=host.querySelector('canvas[data-ready="true"]')
      if(!cv){requestAnimationFrame(mark);return}
      const r=cv.getBoundingClientRect()
      if(!r.width){requestAnimationFrame(mark);return}
      const xy=n=>({pointerId:77,button:0,clientX:r.left+r.width*n,clientY:r.top+r.height*n,preventDefault(){}})
      // Synthetic pointers are never registered with the OS.
      cv.setPointerCapture=()=>{}
      cv.onpointerdown(xy(.22))
      cv.onpointermove(xy(.78))
      cv.onpointerup(xy(.78))
      host.querySelector('.mask-apply').click()
    }
    requestAnimationFrame(mark)
""",
    )
    editor.write_text(source)
